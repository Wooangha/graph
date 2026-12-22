//! Claude's model field (`docs/model-version-spec.md` 4.1): the aliases with the version they last
//! ran as on the machine on screen, the versions seen there to stay on, and the closed field's
//! tooltip. Everything is made from that machine's table at each redraw; nothing is kept.

use std::cmp::Reverse;

use crate::capabilities::{
    ClaudeVersion, SeenModel, claude_label, claude_label_or_id, claude_model_text, claude_version, ran_as,
};

use super::defaults_ui::Shown;
use super::sidebar::DropOption;
use super::standin_ui::ro;

const FOLLOWS: &str = "새 버전이 나오면 따라가요";
const STAYS: &str = "새 버전이 나와도 그대로 써요";

/// The most versions of one family offered to stay on.
const PINNED_PER_FAMILY: usize = 3;

/// `방금`, or `3시간 전에` before a verb.
fn when(ran: &SeenModel, now_ms: i64) -> String {
    let age = crate::quota::age_text(ran.ms.div_euclid(1000), now_ms.div_euclid(1000));
    if age.ends_with('전') { format!("{age}에") } else { age }
}

/// `3시간 전에 Opus 5.6으로 돌았어요`
fn ran_line(ran: &SeenModel, now_ms: i64) -> String {
    let label = claude_label_or_id(&ran.id);
    format!("{} {label}{} 돌았어요", when(ran, now_ms), ro(&label))
}

fn is_alias(names: &[(String, String)], value: &str) -> bool {
    names.iter().any(|(id, _)| !id.is_empty() && id == value)
}

/// The names to stay on, of those in `seen` that can be read: the highest versions of each family,
/// in the order of the aliases (`names`), families without an alias after them.
///
/// Names that read the same (`claude-opus-4-1` and `claude-opus-4-1-20250805`, or with a cloud's
/// prefix) are one version, so one row: `current` if it is one of them, else the one seen last,
/// which this machine's CLI knows. `[1m]` reads as `(1M)` and is a row beside its version.
fn pinned_ids(names: &[(String, String)], seen: &[SeenModel], current: &str) -> Vec<String> {
    struct Pin<'a> {
        id: &'a str,
        ms: i64,
        label: String,
        version: ClaudeVersion,
        /// Its alias's place in the list; the others come last.
        place: usize,
    }
    let mut pins: Vec<Pin> = Vec::new();
    for s in seen {
        let (Some(label), Some(version)) = (claude_label(&s.id), claude_version(&s.id)) else { continue };
        match pins.iter_mut().find(|p| p.label == label) {
            Some(p) if p.id != current && (s.id == current || s.ms >= p.ms) => (p.id, p.ms) = (&s.id, s.ms),
            Some(_) => {}
            None => {
                let place = names.iter().position(|(id, _)| *id == version.family).unwrap_or(usize::MAX);
                pins.push(Pin { id: &s.id, ms: s.ms, label, version, place });
            }
        }
    }
    pins.sort_by(|a, b| {
        let key = |p: &Pin| (p.place, p.version.family.clone(), Reverse(p.version.version.clone()), p.version.long);
        key(a).cmp(&key(b)).then_with(|| a.label.cmp(&b.label))
    });
    let mut out: Vec<String> = Vec::new();
    // The family being listed, its last version and how many it had.
    let mut at: Option<(&str, &[u32], usize)> = None;
    for p in &pins {
        let (family, version) = (p.version.family.as_str(), p.version.version.as_slice());
        let nth = match at {
            Some((f, v, n)) if f == family => n + usize::from(v != version),
            _ => 1,
        };
        at = Some((family, version, nth));
        if nth <= PINNED_PER_FAMILY {
            out.push(p.id.to_string());
        }
    }
    // The value in use that the list doesn't have is on top, in place of the row that reads the same.
    if !current.is_empty() && !is_alias(names, current) && !out.iter().any(|id| id == current) {
        let label = claude_label(current);
        out.retain(|id| label.is_none() || claude_label(id) != label);
        out.insert(0, current.to_string());
    }
    out
}

/// What the model list offers: `default` (the empty item), the aliases of `names`, then the fixed
/// versions. `current`: the value in use, always among them. `seen`: what ran on that machine.
pub(super) fn model_options(
    default: DropOption,
    names: &[(String, String)],
    current: &str,
    seen: &[SeenModel],
    now_ms: i64,
) -> Vec<DropOption> {
    let text = |value: &str| claude_model_text(value, names, seen);
    let aliases = names.iter().filter(|(id, _)| !id.is_empty()).map(|(id, _)| {
        let sub = match ran_as(seen, id) {
            Some(ran) => format!("{FOLLOWS} · {} 확인", when(ran, now_ms)),
            None => FOLLOWS.to_string(),
        };
        DropOption { value: id.clone(), label: format!("{} (최신)", text(id)), sub: Some(sub) }
    });
    let pinned = pinned_ids(names, seen, current).into_iter().map(|id| {
        if claude_label(&id).is_some() {
            return DropOption {
                label: format!("{} 고정", text(&id)),
                sub: Some(format!("{id} · {STAYS}")),
                value: id,
            };
        }
        // Written by an agent or a file: neither an alias of the list nor a version it can read.
        let sub = ran_as(seen, &id).filter(|r| r.id != id).map(|r| ran_line(r, now_ms));
        DropOption { label: text(&id), sub, value: id }
    });
    std::iter::once(default).chain(aliases).chain(pinned).collect()
}

/// The closed field's tooltip for a model picked in it. `seen`: `None` from an older backend, which
/// will never tell the version. `machine`: `None` on this PC.
pub(super) fn picked_tip(
    value: &str,
    names: &[(String, String)],
    seen: Option<&[SeenModel]>,
    machine: Option<&str>,
    now_ms: i64,
) -> Option<String> {
    let machine = machine.unwrap_or("이 PC");
    if claude_label(value).is_some() {
        return Some(format!("{value}{} 고정했어요. {STAYS}", ro(value)));
    }
    let ran = ran_as(seen.unwrap_or_default(), value)
        .filter(|r| r.id != value)
        .map(|r| format!("{machine}에서 {}", ran_line(r, now_ms)));
    if !is_alias(names, value) {
        return ran;
    }
    Some(match (ran, seen) {
        (Some(ran), _) => format!("{FOLLOWS}. {ran}"),
        (None, Some(_)) => format!("{FOLLOWS}. 한 번 돌면 버전이 보여요"),
        (None, None) => FOLLOWS.to_string(),
    })
}

/// The closed field's tooltip for the default: where it comes from (`source`), then what it last
/// ran as.
pub(super) fn default_tip(source: Option<String>, shown: &Shown, now_ms: i64) -> Option<String> {
    let ran = shown.ran.as_ref().map(|r| ran_line(r, now_ms));
    match (source, ran) {
        (Some(source), Some(ran)) => Some(format!("{source}\n{ran}")),
        (source, ran) => source.or(ran),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::defaults_ui::{self, Field, Scope, source_text};
    use crate::model::Runtime;
    use crate::runtime::defaults::{CliDefaults, Found, Origin};

    const HOUR: i64 = 3_600_000;
    /// Now, in these tests.
    const NOW: i64 = 1_000 * HOUR;

    fn seen(asked: &str, id: &str, ms: i64) -> SeenModel {
        SeenModel { asked: asked.into(), id: id.into(), ms }
    }

    fn names() -> Vec<(String, String)> {
        Runtime::ClaudeCli.model_options()
    }

    /// The list for `current`: each item's value, label and second line.
    fn list(current: &str, rows: &[SeenModel]) -> Vec<(String, String, String)> {
        let default = DropOption { value: String::new(), label: "기본값".into(), sub: None };
        model_options(default, &names(), current, rows, NOW)
            .into_iter()
            .map(|o| (o.value, o.label, o.sub.unwrap_or_default()))
            .collect()
    }

    /// The values under the default and the four aliases.
    fn pinned(current: &str, rows: &[SeenModel]) -> Vec<String> {
        list(current, rows).into_iter().skip(5).map(|(value, ..)| value).collect()
    }

    fn row(value: &str, label: &str, sub: &str) -> (String, String, String) {
        (value.into(), label.into(), sub.into())
    }

    /// `docs/model-version-spec.md` V6: the list of 4.1. The aliases' stored values are as before.
    #[test]
    fn v6_the_list_has_the_aliases_then_the_versions_seen() {
        let rows = [
            seen("opus", "claude-opus-5-5", NOW - 90 * HOUR),
            seen("opus", "claude-opus-5-6", NOW - 3 * HOUR),
            seen("sonnet", "claude-sonnet-5-5", NOW - 2_000),
        ];
        assert_eq!(
            list("opus", &rows),
            [
                row("", "기본값", ""),
                row("fable", "Fable (최신)", "새 버전이 나오면 따라가요"),
                row("opus", "Opus 5.6 (최신)", "새 버전이 나오면 따라가요 · 3시간 전에 확인"),
                row("sonnet", "Sonnet 5.5 (최신)", "새 버전이 나오면 따라가요 · 방금 확인"),
                row("haiku", "Haiku (최신)", "새 버전이 나오면 따라가요"),
                row("claude-opus-5-6", "Opus 5.6 고정", "claude-opus-5-6 · 새 버전이 나와도 그대로 써요"),
                row("claude-opus-5-5", "Opus 5.5 고정", "claude-opus-5-5 · 새 버전이 나와도 그대로 써요"),
                row("claude-sonnet-5-5", "Sonnet 5.5 고정", "claude-sonnet-5-5 · 새 버전이 나와도 그대로 써요"),
            ]
        );
        // Nothing seen: no versions to stay on, and the aliases by their names.
        let empty = list("opus", &[]);
        assert_eq!(
            empty.iter().map(|(v, ..)| v.as_str()).collect::<Vec<_>>(),
            ["", "fable", "opus", "sonnet", "haiku"]
        );
        assert_eq!(empty[2].1, "Opus (최신)");
        // An alias turned to another family says both.
        assert_eq!(list("", &[seen("sonnet", "claude-opus-5-6", 1)])[3].1, "Sonnet · Opus 5.6 (최신)");
    }

    /// V6: three versions a family, compared as numbers, whatever setting ran them; the families in
    /// the aliases' order, then the ones without an alias. Names that can't be read are left out.
    #[test]
    fn v6_three_versions_a_family_the_highest_first() {
        let rows = [
            seen("haiku", "claude-3-5-haiku-20241022", 1),
            seen("", "claude-zeta-1", 2),
            seen("x", "claude-newname-7-1", 3),
            seen("opus", "claude-opus-5-9", 9),
            seen("opus", "claude-opus-5-10", 4),
            seen("", "claude-opus-5", 5),
            seen("claude-opus-5-8", "claude-opus-5-8", 6),
            seen("opusplan", "claude-opus-4-10", 7),
            seen("fable", "claude-fable-5-2", 8),
            seen("sonnet", "my-proxy/model", 9),
        ];
        assert_eq!(
            pinned("", &rows),
            [
                "claude-fable-5-2",
                "claude-opus-5-10",
                "claude-opus-5-9",
                "claude-opus-5-8",
                "claude-3-5-haiku-20241022",
                "claude-newname-7-1",
                "claude-zeta-1",
            ]
        );
    }

    /// V6: names that read the same are one row, so no two rows look alike.
    #[test]
    fn v6_names_that_read_the_same_are_one_row() {
        let rows = [
            seen("opus", "claude-opus-4-1", 1),
            seen("claude-opus-4-1", "claude-opus-4-1-20250805", 2),
            seen("", "us.anthropic.claude-opus-4-1-20250805-v1:0", 1),
            seen("opus[1m]", "claude-opus-4-1[1m]", 1),
            seen("a", "claude-opus-4", 1),
            seen("b", "claude-opus-3", 1),
            seen("c", "claude-opus-2", 1),
        ];
        // The one seen last; the long context is beside its version and takes no version's place.
        let rest = ["claude-opus-4-1[1m]", "claude-opus-4", "claude-opus-3"];
        assert_eq!(pinned("", &rows), [&["claude-opus-4-1-20250805"], &rest[..]].concat());
        // The one in use, when it is one of them; also when the table doesn't have it (on top then).
        for current in ["claude-opus-4-1", "claude-opus-4-1@20250805"] {
            assert_eq!(pinned(current, &rows), [&[current], &rest[..]].concat());
        }
        for current in ["", "claude-opus-4-1", "claude-opus-4-1@20250805", "claude-opus-2", "my-proxy/model"] {
            let labels: Vec<String> = list(current, &rows).into_iter().map(|(_, label, _)| label).collect();
            let mut unique = labels.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), labels.len(), "{current}: {labels:?}");
        }
    }

    /// V6: a value in use that the list doesn't have is on top of the versions, once.
    #[test]
    fn v6_the_value_in_use_is_always_in_the_list() {
        let rows = [seen("opus", "claude-opus-5-6", NOW), seen("opusplan", "claude-opus-5-6", NOW - 3 * HOUR)];
        assert_eq!(pinned("claude-opus-5-5", &rows), ["claude-opus-5-5", "claude-opus-5-6"]);
        assert_eq!(pinned("claude-opus-5-6", &rows), ["claude-opus-5-6"], "already there");
        for listed in ["", "opus", "haiku"] {
            assert_eq!(pinned(listed, &rows), ["claude-opus-5-6"], "{listed}");
        }
        // One that can't be read keeps its name, and isn't said to be fixed or to follow.
        assert_eq!(list("my-proxy/model", &rows)[5], row("my-proxy/model", "my-proxy/model", ""));
        assert_eq!(
            list("opusplan", &rows)[5],
            row("opusplan", "opusplan · Opus 5.6", "3시간 전에 Opus 5.6으로 돌았어요")
        );
    }

    /// V6 and 4.1: the tooltip of a picked model.
    #[test]
    fn v6_the_tooltips_of_an_alias_and_a_fixed_version() {
        let rows = [
            seen("opus", "claude-opus-5-6", NOW - 3 * HOUR),
            seen("sonnet", "claude-sonnet-5-5", NOW),
            seen("haiku", "my-proxy/model", NOW - 60_000),
            seen("opusplan", "claude-opus-5-6", NOW - 48 * HOUR),
            seen("my-proxy/model", "my-proxy/model", NOW),
        ];
        let tip = |value: &str, machine| picked_tip(value, &names(), Some(&rows), machine, NOW);
        for (value, machine, want) in [
            ("opus", None, "새 버전이 나오면 따라가요. 이 PC에서 3시간 전에 Opus 5.6으로 돌았어요"),
            ("opus", Some("서버"), "새 버전이 나오면 따라가요. 서버에서 3시간 전에 Opus 5.6으로 돌았어요"),
            ("sonnet", None, "새 버전이 나오면 따라가요. 이 PC에서 방금 Sonnet 5.5로 돌았어요"),
            ("haiku", None, "새 버전이 나오면 따라가요. 이 PC에서 1분 전에 my-proxy/model로 돌았어요"),
            ("fable", None, "새 버전이 나오면 따라가요. 한 번 돌면 버전이 보여요"),
            ("claude-opus-5-5", None, "claude-opus-5-5로 고정했어요. 새 버전이 나와도 그대로 써요"),
            ("claude-opus-5-6", None, "claude-opus-5-6으로 고정했어요. 새 버전이 나와도 그대로 써요"),
            ("opusplan", None, "이 PC에서 2일 전에 Opus 5.6으로 돌았어요"),
        ] {
            assert_eq!(tip(value, machine).as_deref(), Some(want), "{value}");
        }
        assert_eq!(tip("my-proxy/model", None), None, "nothing to add to its name");
        assert_eq!(tip("other/model", None), None);
    }

    /// V6 and 4.1: the default's tooltip keeps its source and adds what ran.
    #[test]
    fn v6_the_tooltip_of_a_default_adds_what_ran() {
        let found = Found::new("opus", Origin::File { path: "~/.claude/settings.json".into(), key: "model".into() });
        let opus = CliDefaults { model: Some(found), effort: None, problems: vec![] };
        let none = CliDefaults { model: None, effort: None, problems: vec![] };
        let rows = [seen("opus", "claude-opus-5-6", NOW - 3 * HOUR), seen("", "claude-opus-5-5", NOW)];
        let tip = |graph: &str, cli: Option<&CliDefaults>, rows: &[SeenModel], machine| {
            let rt = Runtime::ClaudeCli;
            let shown = defaults_ui::shown_default(Scope::Agent, rt, "", graph, cli, Field::Model, &names(), rows);
            default_tip(source_text(machine, rt, Field::Model, &shown), &shown, NOW)
        };
        let source = "이 PC의 ~/.claude/settings.json에 있는 \"model\" 값이에요";
        assert_eq!(tip("", Some(&opus), &rows, None).unwrap(), format!("{source}\n3시간 전에 Opus 5.6으로 돌았어요"));
        assert_eq!(tip("", Some(&opus), &[], None).unwrap(), source, "not seen: as before");
        assert_eq!(
            tip("opus", Some(&opus), &rows, None).unwrap(),
            "개요 설정의 기본 모델에서 정했어요\n3시간 전에 Opus 5.6으로 돌았어요"
        );
        assert_eq!(
            tip("", Some(&none), &rows, Some("서버")).unwrap(),
            "서버의 Claude 설정에 모델이 없어서 계정 기본값을 써요\n방금 Opus 5.5로 돌았어요"
        );
        assert_eq!(tip("", None, &rows, None), None, "waiting, or an older backend");
    }

    /// V9 (section 6): what an older backend's screens show. A fixed version still reads, the only
    /// one listed is the value in use, and nothing promises a version that won't come.
    #[test]
    fn v9_with_an_older_backend_the_texts_are_the_old_ones() {
        let tip = |value: &str| picked_tip(value, &names(), None, None, NOW);
        assert_eq!(tip("opus").as_deref(), Some("새 버전이 나오면 따라가요"));
        assert_eq!(tip("claude-opus-5-5").unwrap(), "claude-opus-5-5로 고정했어요. 새 버전이 나와도 그대로 써요");
        assert_eq!(tip("my-proxy/model"), None);
        let list = list("claude-opus-5-5", &[]);
        let labels: Vec<&str> = list.iter().map(|(_, label, _)| label.as_str()).collect();
        assert_eq!(labels, ["기본값", "Fable (최신)", "Opus (최신)", "Sonnet (최신)", "Haiku (최신)", "Opus 5.5 고정"]);
        let shown = |node: &str| {
            let (rt, field) = (Runtime::ClaudeCli, Field::Model);
            defaults_ui::shown_default(Scope::Agent, rt, node, "", None, field, &names(), &[]).text
        };
        assert_eq!([shown("opus"), shown("claude-opus-5-5"), shown("")], ["Opus", "Opus 5.5", "기본값"]);
    }
}
