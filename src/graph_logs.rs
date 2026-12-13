//! A graph's history on disk, next to its small state file: `logs/<graph id>/<node id>.jsonl` with
//! every log entry of a node, and `requests.jsonl` with the finished requests that were pruned.
//!
//! The files are only ever appended to, one JSON object per line. Writes reach the disk at most
//! [`SYNC_EVERY`] later; a line cut off by a crash is skipped when reading.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::runtime::{LogEntry, Request};

const SYNC_EVERY: Duration = Duration::from_secs(5);

pub const REQUESTS_FILE: &str = "requests.jsonl";

pub fn node_file(node: u64) -> String {
    format!("{node}.jsonl")
}

/// The end of a node's log file.
#[derive(Debug, Default)]
pub struct LogTail {
    pub entries: Vec<LogEntry>,
    /// Entries before those.
    pub older: u64,
}

impl LogTail {
    /// The seq after the last entry.
    pub fn next_seq(&self) -> u64 {
        self.entries.last().map_or(0, |e| e.seq + 1)
    }
}

/// The last `keep` entries of the log at `path` (none if it doesn't exist).
pub fn read_tail(path: &Path, keep: usize) -> std::io::Result<LogTail> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(LogTail::default()),
        Err(e) => return Err(e),
    };
    let mut reader = BufReader::new(file);
    let mut lines: VecDeque<Vec<u8>> = VecDeque::new();
    let mut older = 0;
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        lines.push_back(line);
        if lines.len() > keep {
            lines.pop_front();
            older += 1;
        }
    }
    let mut entries: Vec<LogEntry> = Vec::with_capacity(lines.len());
    for line in lines {
        if let Ok(e) = serde_json::from_slice::<LogEntry>(&line)
            && entries.last().is_none_or(|last| e.seq > last.seq)
        {
            entries.push(e);
        }
    }
    Ok(LogTail { entries, older })
}

/// An open file that grows by whole lines.
struct Appender {
    file: File,
    len: u64,
    dirty: bool,
}

impl Appender {
    fn open(path: &Path) -> std::io::Result<Self> {
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        let mut len = file.seek(SeekFrom::End(0))?;
        // A crash may have cut the last line off: the next one must not continue it.
        if len > 0 {
            let mut last = [0u8];
            file.seek(SeekFrom::Start(len - 1))?;
            file.read_exact(&mut last)?;
            if last != *b"\n" {
                file.write_all(b"\n")?;
                len += 1;
            }
        }
        Ok(Self { file, len, dirty: true })
    }

    /// Appends all of `items` or, as far as the disk allows, none.
    fn append<T: Serialize>(&mut self, items: &[T]) -> Result<()> {
        let mut bytes = Vec::new();
        for item in items {
            serde_json::to_writer(&mut bytes, item)?;
            bytes.push(b'\n');
        }
        self.dirty = true;
        let written = self.file.seek(SeekFrom::Start(self.len)).and_then(|_| self.file.write_all(&bytes));
        if let Err(e) = written {
            self.file.set_len(self.len).ok();
            return Err(e.into());
        }
        self.len += bytes.len() as u64;
        Ok(())
    }

    fn sync(&mut self) -> std::io::Result<()> {
        if self.dirty {
            self.file.sync_data()?;
            self.dirty = false;
        }
        Ok(())
    }
}

/// Writes one graph's files. Keeps them open between saves.
pub struct GraphLogs {
    dir: PathBuf,
    /// Open node logs, each with the seq after its last entry.
    nodes: HashMap<u64, (Appender, u64)>,
    synced: Instant,
}

impl GraphLogs {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, nodes: HashMap::new(), synced: Instant::now() }
    }

    pub fn node_path(&self, node: u64) -> PathBuf {
        self.dir.join(node_file(node))
    }

    /// Appends `entries` to `node`'s log, after emptying it if `clear`.
    pub fn append(&mut self, node: u64, clear: bool, entries: &[LogEntry]) -> Result<()> {
        let path = self.node_path(node);
        let context = || format!("writing {}", path.display());
        if clear {
            self.nodes.remove(&node);
            remove_if_there(&path).with_context(context)?;
        }
        let Some(first) = entries.first() else { return Ok(()) };
        if self.next_seq(node).with_context(context)? > first.seq {
            // The id belongs to a new agent now; the old one's log is kept under another name.
            self.set_aside(node).with_context(context)?;
        }
        if !self.nodes.contains_key(&node) {
            std::fs::create_dir_all(&self.dir).with_context(context)?;
            self.nodes.insert(node, (Appender::open(&path).with_context(context)?, 0));
        }
        let (file, next) = self.nodes.get_mut(&node).expect("just opened");
        file.append(entries).with_context(context)?;
        *next = entries.last().map_or(*next, |e| e.seq + 1);
        Ok(())
    }

    fn next_seq(&self, node: u64) -> std::io::Result<u64> {
        match self.nodes.get(&node) {
            Some((_, next)) => Ok(*next),
            None => Ok(read_tail(&self.node_path(node), 1)?.next_seq()),
        }
    }

    /// Appends pruned requests. They leave the state file right after, so this is on disk when it
    /// returns.
    pub fn append_requests(&mut self, requests: &[Request]) -> Result<()> {
        if requests.is_empty() {
            return Ok(());
        }
        let path = self.dir.join(REQUESTS_FILE);
        let context = || format!("writing {}", path.display());
        std::fs::create_dir_all(&self.dir).with_context(context)?;
        let mut file = Appender::open(&path).with_context(context)?;
        file.append(requests).with_context(context)?;
        file.sync().with_context(context)
    }

    /// Sets the logs of nodes that are no longer in the graph aside, so an agent that gets the
    /// same id later starts with its own.
    pub fn keep_only(&mut self, nodes: &HashSet<u64>) -> std::io::Result<()> {
        let files = match std::fs::read_dir(&self.dir) {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let gone: Vec<u64> = files
            .filter_map(|f| f.ok()?.file_name().to_str()?.strip_suffix(".jsonl")?.parse().ok())
            .filter(|id| !nodes.contains(id))
            .collect();
        gone.into_iter().try_for_each(|id| self.set_aside(id))
    }

    fn set_aside(&mut self, node: u64) -> std::io::Result<()> {
        self.nodes.remove(&node);
        let now = chrono::Utc::now().timestamp_millis();
        let to = (0..)
            .map(|i| self.dir.join(format!("{node}.deleted-{}.jsonl", now + i)))
            .find(|p| !p.exists())
            .expect("a free name");
        std::fs::rename(self.node_path(node), to)
    }

    /// Flushes what was written to the disk, if that is due at `now`.
    pub fn sync_due(&mut self, now: Instant) -> std::io::Result<()> {
        if now.saturating_duration_since(self.synced) < SYNC_EVERY {
            return Ok(());
        }
        self.synced = now;
        self.sync()
    }

    pub fn sync(&mut self) -> std::io::Result<()> {
        self.nodes.values_mut().try_for_each(|(file, _)| file.sync())
    }

    /// Lets go of every file, so the folder can be deleted.
    pub fn close(&mut self) {
        self.nodes.clear();
    }
}

fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("aig-logs-{tag}-{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn entries(seqs: std::ops::Range<u64>) -> Vec<LogEntry> {
        seqs.map(|seq| LogEntry { seq, text: format!("줄 {seq}\n둘째"), ..Default::default() }).collect()
    }

    fn seqs(tail: &LogTail) -> Vec<u64> {
        tail.entries.iter().map(|e| e.seq).collect()
    }

    #[test]
    fn entries_append_across_restarts_and_a_torn_line_is_skipped() {
        let dir = TempDir::new("append");
        let mut logs = GraphLogs::new(dir.0.clone());
        logs.append(1, false, &entries(0..3)).unwrap();
        logs.append(1, false, &entries(3..4)).unwrap();
        logs.sync().unwrap();
        let path = logs.node_path(1);
        drop(logs);
        // A crash in the middle of a line.
        OpenOptions::new().append(true).open(&path).unwrap().write_all(br#"{"time":"1","te"#).unwrap();
        let mut logs = GraphLogs::new(dir.0.clone());
        logs.append(1, false, &entries(4..6)).unwrap();
        let all = read_tail(&path, usize::MAX).unwrap();
        assert_eq!(seqs(&all), [0, 1, 2, 3, 4, 5]);
        assert_eq!(all.entries[5].text, "줄 5\n둘째");
        let tail = read_tail(&path, 2).unwrap();
        assert_eq!((seqs(&tail), tail.next_seq()), (vec![4, 5], 6));
        assert!(tail.older >= 4);
    }

    #[test]
    fn a_cleared_log_starts_over_and_a_reused_id_keeps_the_old_log_aside() {
        let dir = TempDir::new("clear");
        let mut logs = GraphLogs::new(dir.0.clone());
        logs.append(1, false, &entries(0..3)).unwrap();
        logs.append(1, true, &entries(4..5)).unwrap();
        assert_eq!(seqs(&read_tail(&logs.node_path(1), 9).unwrap()), [4]);
        // Deleted and created again between two saves: the new agent counts from 0.
        logs.append(1, false, &entries(0..2)).unwrap();
        assert_eq!(seqs(&read_tail(&logs.node_path(1), 9).unwrap()), [0, 1]);
        // Deleted for good.
        logs.keep_only(&HashSet::from([2])).unwrap();
        assert!(!logs.node_path(1).exists());
        let aside = std::fs::read_dir(&dir.0).unwrap().count();
        assert_eq!(aside, 2, "both old logs are still there");
        logs.append(1, true, &[]).unwrap();
        assert!(!logs.node_path(1).exists());
    }
}
