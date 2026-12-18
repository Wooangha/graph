use super::*;

struct Fixture {
    loaded: Loaded,
    node: u64,
    dir: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("wovi-older-log-{}", crate::remote::random_token()));
        let mut graph = Graph::default();
        let node = graph.add_agent(crate::model::Runtime::ClaudeCli, 0., 0.);
        let rt = AgentRuntime::inert();
        rt.sync_graph(&graph);
        Self {
            loaded: Loaded {
                id: "test".into(),
                rt,
                saved: AtomicU64::new(0),
                files: Mutex::new(GraphFiles {
                    logs: GraphLogs::new(dir.clone()),
                    state: None,
                    workspace: None,
                    nodes_rev: None,
                }),
            },
            node,
            dir,
        }
    }

    fn push(&self, text: impl Into<String>) {
        self.loaded.rt.lock().nodes.get_mut(&self.node).unwrap().push_log(LogKind::System, text);
    }

    fn save(&self) {
        for batch in self.loaded.rt.take_save().logs {
            self.loaded.files().logs.append(batch.node, batch.clear, &batch.entries).unwrap();
            self.loaded.rt.log_written(&batch);
        }
    }

    fn request(&self, pairs: &[(&str, &str)]) -> Result<Value, (u16, String)> {
        let query: Vec<_> = pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect();
        crate::remote::test_full_log(&self.loaded, self.node, &query)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.loaded.files().logs.close();
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

fn seqs(page: &Value) -> Vec<u64> {
    page["entries"].as_array().unwrap().iter().map(|entry| entry["seq"].as_u64().unwrap()).collect()
}

#[test]
fn older_log_pages_join_saved_and_unsaved_entries_and_ignore_since() {
    let f = Fixture::new();
    for i in 0..6 {
        f.push(format!("line {i}"));
    }
    f.save();
    for i in 6..10 {
        f.push(format!("line {i}"));
    }
    let page = f.request(&[("before", "9"), ("limit", "3"), ("since", "999")]).unwrap();
    assert_eq!(seqs(&page), vec![6, 7, 8]);
    assert_eq!(page["older"], 6);
    assert_eq!(page["lost"], 0);
    assert_eq!(seqs(&f.request(&[("before", "7"), ("limit", "3")]).unwrap()), vec![4, 5, 6]);
    let empty = f.request(&[("before", "0")]).unwrap();
    assert!(seqs(&empty).is_empty());
    assert_eq!(empty["older"], 0);
}

#[test]
fn older_log_pages_drop_rewritten_user_messages_before_filtering_the_window() {
    let f = Fixture::new();
    let request = f.loaded.rt.user_message(f.node, "old text".into()).unwrap().request_id;
    f.push("between messages");
    f.save();
    f.loaded.rt.edit_queued(request, "new text".into()).unwrap();
    let page = f.request(&[("before", "2")]).unwrap();
    assert_eq!(seqs(&page), vec![1]);
    assert_eq!(page["older"], 0);
}

#[test]
fn older_log_byte_limit_retains_the_newest_entries_and_allows_a_single_oversized_entry() {
    let f = Fixture::new();
    for _ in 0..3 {
        f.push("x".repeat(2 * 1024 * 1024));
    }
    let page = f.request(&[("before", "3"), ("limit", "3")]).unwrap();
    assert_eq!(seqs(&page), vec![2]);
    assert_eq!(page["older"], 2);
    f.push("large".repeat(1024 * 1024));
    let page = f.request(&[("before", "4"), ("limit", "3")]).unwrap();
    assert_eq!(seqs(&page), vec![3]);
    assert_eq!(page["older"], 3);
    assert!(page["entries"][0]["text"].as_str().unwrap().len() > 4 * 1024 * 1024);
}

#[test]
fn older_log_limit_defaults_to_five_hundred_and_caps_at_two_thousand() {
    let f = Fixture::new();
    for i in 0..1000 {
        f.push(format!("line {i}"));
    }
    f.save();
    for i in 1000..2500 {
        f.push(format!("line {i}"));
    }
    let default = f.request(&[("before", "2500")]).unwrap();
    assert_eq!(seqs(&default), (2000..2500).collect::<Vec<_>>());
    assert_eq!(default["older"], 2000);
    let capped = f.request(&[("before", "2500"), ("limit", "99999")]).unwrap();
    assert_eq!(seqs(&capped), (500..2500).collect::<Vec<_>>());
    assert_eq!(capped["older"], 500);
}

#[test]
fn older_log_rejects_zero_and_nonnumeric_limits() {
    let f = Fixture::new();
    let statuses: Vec<_> = ["0", "abc"]
        .into_iter()
        .map(|limit| match f.request(&[("before", "100"), ("limit", limit)]) {
            Ok(_) => 200,
            Err((status, _)) => status,
        })
        .collect();
    assert_eq!(statuses, vec![400, 400]);
}

#[test]
fn full_log_without_before_keeps_the_existing_response_bytes() {
    let f = Fixture::new();
    for i in 0..4 {
        f.push(format!("line {i}"));
    }
    f.save();
    f.push("unsaved");
    let all = f.loaded.rt.lock().nodes[&f.node].log.clone();
    for since in [0, 2, 100] {
        let entries: Vec<_> = all.iter().filter(|entry| entry.seq >= since).cloned().collect();
        let next = entries.last().map_or(since, |entry| entry.seq + 1);
        let expected = json!({"entries":entries,"more":false,"next_seq":next,"lost":0}).to_string();
        let value = since.to_string();
        assert_eq!(f.request(&[("since", &value)]).unwrap().to_string().as_bytes(), expected.as_bytes());
        assert_eq!(
            f.request(&[("since", &value), ("limit", "abc")]).unwrap().to_string().as_bytes(),
            expected.as_bytes()
        );
    }
    let large = Fixture::new();
    for _ in 0..3 {
        large.push("x".repeat(2 * 1024 * 1024));
    }
    let first = large.loaded.rt.lock().nodes[&large.node].log[0].clone();
    let expected = json!({"entries":[first],"more":true,"next_seq":first.seq+1,"lost":0}).to_string();
    assert_eq!(large.request(&[]).unwrap().to_string().as_bytes(), expected.as_bytes());
}

#[test]
fn older_log_keeps_the_existing_lost_count_and_reports_unknown_nodes() {
    let f = Fixture::new();
    for _ in 0..2001 {
        f.push("before storage");
    }
    let (_, _, lost) = f.loaded.full_log(f.node, 0, usize::MAX).unwrap();
    assert!(lost > 0);
    let page = f.request(&[("before", "2001"), ("limit", "1")]).unwrap();
    assert_eq!(page["lost"], lost);
    let query = vec![("before".to_string(), "2001".to_string())];
    assert_eq!(crate::remote::test_full_log(&f.loaded, u64::MAX, &query), Err((404, "unknown node".into())));
}
