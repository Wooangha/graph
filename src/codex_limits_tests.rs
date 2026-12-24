//! `docs/quota-routing-spec.md` 11, "사이드바의 Codex 값" 1–4.

use serde_json::{Value, json};

use super::*;
use crate::model::Runtime;
use crate::quota::{
    AccountQuota, QuotaInfo, parse_codex_live_rate_limits, parse_codex_rate_limits, quota_retry_plan,
    with_test_codex_quota,
};

const NOW: i64 = 1_797_000_000;
const DAY: i64 = 86_400;
/// Later than any day this test runs: the parsers go by the clock.
const LATER: i64 = 4_000_000_000;

/// An answer of `account/rateLimits/read` with these shares used, and `extra` over it.
fn answer(five_hour: f64, weekly: f64, reached: Value, credits: Value) -> Value {
    json!({"rateLimits": {
        "primary": {"usedPercent": five_hour, "windowDurationMins": 300, "resetsAt": LATER},
        "secondary": {"usedPercent": weekly, "windowDurationMins": 10080, "resetsAt": LATER},
        "credits": credits, "planType": "plus", "rateLimitReachedType": reached}})
}

fn note(answer: &Value) -> Option<String> {
    let note = parse_codex_live_rate_limits(answer).unwrap().note;
    assert!(!note.as_deref().unwrap_or_default().contains("한도 도달"), "{note:?}");
    note
}

#[test]
fn the_status_line_goes_by_the_permission_before_the_shares() {
    let member = |what: &str| json!(format!("workspace_member_{what}"));
    let owner = |what: &str| json!(format!("workspace_owner_{what}"));
    let (credits, limit) = ("워크스페이스 크레딧을 다 썼어요", "워크스페이스 사용 한도에 닿았어요");
    let still = "다 쓴 것으로 나오지만 지금 쓸 수 있어요";
    let blocked = "남은 양이 있지만 지금은 쓸 수 없어요";
    let reached = "한도에 닿았어요";
    let plain = json!("rate_limit_reached");
    let unknown = json!("something_new");
    // (`rateLimitReachedType`, then the line for: `true`, `false` and `null` or no answer, each with
    // a used-up window and without one).
    type Lines<'a> = [Option<&'a str>; 2];
    let rows: Vec<(Value, Lines, Lines, Lines)> = vec![
        (Value::Null, [Some(still), None], [None, Some(blocked)], [None, None]),
        (plain, [Some(still), None], [None, Some(blocked)], [None, Some(reached)]),
        (unknown, [Some(still), None], [None, Some(blocked)], [None, Some(reached)]),
        (json!({"new": "shape"}), [Some(still), None], [None, Some(blocked)], [None, Some(reached)]),
        (owner("credits_depleted"), [Some(still), None], [Some(credits); 2], [Some(credits); 2]),
        (member("credits_depleted"), [Some(still), None], [Some(credits); 2], [Some(credits); 2]),
        (owner("usage_limit_reached"), [Some(still), None], [Some(limit); 2], [Some(limit); 2]),
        (member("usage_limit_reached"), [Some(still), None], [Some(limit); 2], [Some(limit); 2]),
    ];
    let none = json!({"hasCredits": false, "unlimited": false, "balance": "0"});
    let some = json!({"hasCredits": true, "unlimited": false, "balance": "12"});
    for (kind, allowed, not_allowed, unsaid) in rows {
        let cases = [
            (Some(json!(true)), allowed),
            (Some(json!(false)), not_allowed),
            (Some(Value::Null), unsaid),
            (None, unsaid),
        ];
        for (permission, lines) in cases {
            for (shares, line) in [[(100., 40.), (40., 100.)], [(99.9, 40.); 2]].into_iter().zip(lines) {
                for (five_hour, weekly) in shares {
                    let what = format!("{kind} {permission:?} {five_hour} {weekly}");
                    let mut asked = answer(five_hour, weekly, kind.clone(), none.clone());
                    if let Some(permission) = &permission {
                        asked["ordinaryUsageAllowed"] = permission.clone();
                    }
                    assert_eq!(note(&asked).as_deref(), line, "{what}");
                    // With credits: after the line, or alone.
                    asked["rateLimits"]["credits"] = some.clone();
                    let with_credits = match line {
                        Some(line) if line == blocked => {
                            "요금제 사용량은 지금 쓸 수 없어요 · 크레딧 잔액 12".to_string()
                        }
                        Some(line) => format!("{line} · 크레딧 잔액 12"),
                        None => "크레딧 잔액 12".to_string(),
                    };
                    assert_eq!(note(&asked), Some(with_credits), "{what}");
                }
            }
        }
    }
}

#[test]
fn a_session_file_says_the_same_without_a_permission() {
    let read = |used: f64, reached: Value, credits: Value| {
        // The permission is not read from a file, whatever is in it.
        let rl = json!({"primary": {"used_percent": used, "window_minutes": 300}, "credits": credits,
            "rate_limit_reached_type": reached, "ordinary_usage_allowed": false, "ordinaryUsageAllowed": false,
            "rateLimitResetCredits": {"availableCount": 3}});
        let q = parse_codex_rate_limits(&rl).unwrap();
        assert_eq!(q.resets, None);
        q.note
    };
    let credits = json!({"has_credits": true, "balance": "12"});
    assert_eq!(read(40., Value::Null, Value::Null), None);
    assert_eq!(read(100., json!("rate_limit_reached"), Value::Null), None);
    assert_eq!(read(40., json!("rate_limit_reached"), Value::Null).as_deref(), Some("한도에 닿았어요"));
    assert_eq!(
        read(100., json!("workspace_member_credits_depleted"), Value::Null).as_deref(),
        Some("워크스페이스 크레딧을 다 썼어요")
    );
    assert_eq!(read(40., Value::Null, credits.clone()).as_deref(), Some("크레딧 잔액 12"));
    assert_eq!(read(40., json!("rate_limit_reached"), credits).as_deref(), Some("한도에 닿았어요 · 크레딧 잔액 12"));
}

#[test]
fn resets_are_counted_by_the_count_and_end_with_the_first() {
    let credit = |status: &str, expires: Value| {
        json!({"id": "secret-id", "grantedAt": 1, "resetType": "codexRateLimits", "status": status,
            "title": "Reset", "description": "Usage limit reset", "expiresAt": expires})
    };
    let resets = |left, first_expires_at| Some(LimitResets { left, first_expires_at });
    for (value, want) in [
        (json!({"availableCount": 0, "credits": []}), None),
        (json!({"availableCount": -1}), None),
        (json!({"availableCount": null}), None),
        (json!({"availableCount": "3"}), None),
        (json!({"credits": [credit("available", json!(NOW + DAY))]}), None),
        (json!(null), None),
        (json!(3), None),
        (json!({"availableCount": 1}), resets(1, None)),
        (json!({"availableCount": 3, "credits": null}), resets(3, None)),
        (json!({"availableCount": 3, "credits": []}), resets(3, None)),
        (json!({"availableCount": 1, "credits": [credit("available", json!(null))]}), resets(1, None)),
        (json!({"availableCount": 1, "credits": [credit("available", json!(NOW))]}), resets(1, None)),
        // Fewer than the count, some without an end, the earliest not first.
        (
            json!({"availableCount": 5, "credits": [
                credit("available", json!(NOW + 3 * DAY)),
                credit("available", json!(null)),
                credit("available", json!(NOW + 2 * DAY)),
                credit("available", json!(NOW - DAY)),
            ]}),
            resets(5, Some(NOW + 2 * DAY)),
        ),
        // Only those that can be used say when.
        (
            json!({"availableCount": 1, "credits": [
                credit("redeeming", json!(NOW + 60)),
                credit("redeemed", json!(NOW + 60)),
                credit("unknown", json!(NOW + 60)),
                credit("available", json!(NOW + DAY)),
            ]}),
            resets(1, Some(NOW + DAY)),
        ),
        (json!({"availableCount": 1, "credits": [credit("redeeming", json!(NOW + 60))]}), resets(1, None)),
    ] {
        assert_eq!(read_resets(&value, NOW), want, "{value}");
    }

    // Through the answer: only the two values are kept.
    let mut asked = answer(100., 40., Value::Null, Value::Null);
    asked["rateLimitResetCredits"] = json!({"availableCount": 3, "credits": [credit("available", json!(LATER))]});
    let q = parse_codex_live_rate_limits(&asked).unwrap();
    let sent = serde_json::to_value(&q).unwrap();
    assert_eq!(sent["resets"], json!({"left": 3, "first_expires_at": LATER}));
    assert_eq!(serde_json::from_value::<AccountQuota>(sent).unwrap(), q);
    asked["rateLimitResetCredits"] = json!({"availableCount": 2, "credits": null});
    let sent = serde_json::to_value(parse_codex_live_rate_limits(&asked).unwrap()).unwrap();
    assert_eq!(sent["resets"], json!({"left": 2}));
}

#[test]
fn the_date_goes_when_it_has_passed() {
    let at = chrono::DateTime::from_timestamp(NOW + DAY, 0).unwrap().with_timezone(&chrono::Local);
    let until = at.format("%-m월 %-d일 %H:%M까지").to_string();
    let text = |left, first_expires_at, now| resets_text(&LimitResets { left, first_expires_at }, now);
    assert_eq!(text(1, None, NOW).as_deref(), Some("한도 초기화 1번 남음"));
    assert_eq!(text(3, None, NOW).as_deref(), Some("한도 초기화 3번 남음"));
    assert_eq!(text(1, Some(NOW + DAY), NOW), Some(format!("한도 초기화 1번 남음 · {until}")));
    assert_eq!(text(3, Some(NOW + DAY), NOW), Some(format!("한도 초기화 3번 남음 · 1번은 {until}")));
    assert_eq!(text(3, Some(NOW + DAY), NOW + DAY - 1), Some(format!("한도 초기화 3번 남음 · 1번은 {until}")));
    assert_eq!(text(3, Some(NOW + DAY), NOW + DAY).as_deref(), Some("한도 초기화 3번 남음"));
    assert_eq!(text(1, Some(i64::MAX), NOW).as_deref(), Some("한도 초기화 1번 남음"), "no such day");
    assert_eq!(text(0, None, NOW), None, "a backend that sends 0");
}

#[test]
fn older_and_newer_apps_read_each_other() {
    // A CLI without the two values: nothing new in the answer, on the wire either.
    let old = parse_codex_live_rate_limits(&answer(12., 40., Value::Null, Value::Null)).unwrap();
    assert_eq!((&old.note, &old.resets), (&None, &None));
    let mut sent = serde_json::to_value(&old).unwrap();
    assert!(sent.get("resets").is_none());
    assert_eq!(serde_json::from_value::<AccountQuota>(sent.clone()).unwrap(), old);
    sent["resets"] = json!({"left": 2, "first_expires_at": 5, "kind": "weekly"});
    sent["something_new"] = json!([1]);
    let read: AccountQuota = serde_json::from_value(sent).unwrap();
    assert_eq!(read.resets, Some(LimitResets { left: 2, first_expires_at: Some(5) }));
    let QuotaInfo::Available(empty) =
        serde_json::from_value(json!({"Available": {"windows": [], "resets": {}}})).unwrap()
    else {
        panic!("a reading")
    };
    assert_eq!(empty.resets, Some(LimitResets::default()));
}

/// Neither value moves a retry or what `list_peers` says, and nothing here can use a reset.
#[test]
fn retries_and_list_peers_do_not_go_by_them() {
    let now = crate::quota::now_secs();
    let mut plain = answer(12., 100., json!("rate_limit_reached"), Value::Null);
    plain["rateLimits"]["primary"]["resetsAt"] = json!(now + 3600);
    plain["rateLimits"]["secondary"]["resetsAt"] = json!(now + 2 * DAY);
    let seen = |asked: &Value| {
        let mut q = parse_codex_live_rate_limits(asked).unwrap();
        q.observed_at = Some(now);
        crate::quota_ahead::remember(Runtime::CodexCli, &QuotaInfo::Available(q.clone()));
        let peers = crate::quota_ahead::runtime_usage(Runtime::CodexCli, now).unwrap();
        let plan = with_test_codex_quota(q, || quota_retry_plan(Runtime::CodexCli, "usage limit", now, 0, None));
        (peers, format!("{plan:?}"))
    };
    let without = seen(&plain);
    assert_eq!(without.0["weekly_used"], 100);
    for allowed in [true, false] {
        let mut asked = plain.clone();
        asked["ordinaryUsageAllowed"] = json!(allowed);
        asked["rateLimitResetCredits"] =
            json!({"availableCount": 3, "credits": [{"status": "available", "expiresAt": now + 60}]});
        assert!(parse_codex_live_rate_limits(&asked).unwrap().resets.is_some());
        assert_eq!(seen(&asked), without, "{allowed}");
    }

    let call = ["rateLimitResetCredit", "consume"].join("/");
    let mut folders = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
    let mut read = 0;
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|e| e == "rs" || e == "js") {
                read += 1;
                assert!(!std::fs::read_to_string(&path).unwrap().contains(&call), "{}", path.display());
            }
        }
    }
    assert!(read > 50, "{read} files");
}
