//! What a Codex account says beside its windows: whether it can be used now, and the limit resets
//! saved to it (`docs/quota-routing-spec.md` 2.6). For showing only: when a turn is tried again and
//! what `list_peers` says don't go by these. The app never uses a reset.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::quota::LimitWindow;

/// The limit resets left on the account.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitResets {
    /// At least 1: without one there is no `LimitResets`.
    #[serde(default)]
    pub left: u64,
    /// When the first of them ends (unix seconds), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_expires_at: Option<i64>,
}

/// Whether a window has nothing left.
pub fn used_up(windows: &[LimitWindow]) -> bool {
    windows.iter().any(|w| w.used_percent >= 100.)
}

/// The status line. `allowed`: `ordinaryUsageAllowed`, where the reading has it; it is believed
/// over the shares used. `reached`: `rateLimitReachedType`. `balance`: of an account with credits.
pub fn status_note(allowed: Option<bool>, used_up: bool, reached: &Value, balance: Option<&str>) -> Option<String> {
    let status = match (allowed, reached.as_str()) {
        (Some(true), _) => used_up.then_some("다 쓴 것으로 나오지만 지금 쓸 수 있어요"),
        (_, Some("workspace_owner_credits_depleted" | "workspace_member_credits_depleted")) => {
            Some("워크스페이스 크레딧을 다 썼어요")
        }
        (_, Some("workspace_owner_usage_limit_reached" | "workspace_member_usage_limit_reached")) => {
            Some("워크스페이스 사용 한도에 닿았어요")
        }
        // The bar at 0% and its warning say it already.
        _ if used_up => None,
        // What is blocked is the plan's own usage: credits may still do.
        (Some(false), _) if balance.is_some() => Some("요금제 사용량은 지금 쓸 수 없어요"),
        (Some(false), _) => Some("남은 양이 있지만 지금은 쓸 수 없어요"),
        (None, _) => (!reached.is_null()).then_some("한도에 닿았어요"),
    };
    let balance = balance.map(|b| format!("크레딧 잔액 {b}"));
    match (status, balance) {
        (Some(status), Some(balance)) => Some(format!("{status} · {balance}")),
        (status, balance) => status.map(String::from).or(balance),
    }
}

/// Reads `rateLimitResetCredits`, asked at `now`. The count is always `availableCount`: the list
/// may be missing or shorter.
pub fn read_resets(credits: &Value, now: i64) -> Option<LimitResets> {
    let left = credits["availableCount"].as_u64().filter(|&n| n > 0)?;
    let first_expires_at = credits["credits"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["status"] == "available")
        .filter_map(|c| c["expiresAt"].as_i64())
        .filter(|&at| at > now)
        .min();
    Some(LimitResets { left, first_expires_at })
}

/// "한도 초기화 3번 남음 · 1번은 12월 31일 02:24까지", in this PC's time zone. A time that has passed
/// since the reading is left out.
#[cfg(any(feature = "gui", test))]
pub fn resets_text(resets: &LimitResets, now: i64) -> Option<String> {
    let LimitResets { left, first_expires_at } = *resets;
    if left == 0 {
        return None;
    }
    let until = first_expires_at
        .filter(|&at| at > now)
        .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
        .map(|at| at.with_timezone(&chrono::Local).format("%-m월 %-d일 %H:%M까지"));
    Some(match until {
        Some(until) if left == 1 => format!("한도 초기화 1번 남음 · {until}"),
        Some(until) => format!("한도 초기화 {left}번 남음 · 1번은 {until}"),
        None => format!("한도 초기화 {left}번 남음"),
    })
}

/// How to use a reset, below [`resets_text`] while a window is used up.
#[cfg(feature = "gui")]
pub const HOW_TO_RESET: &str = "터미널에서 codex를 열고 /usage로 써요";

/// The tooltip of [`resets_text`].
#[cfg(feature = "gui")]
pub const RESETS_TIP: &str = "다 쓴 한도를 한 번 다시 채워요. 어느 한도인지는 요금제마다 달라요. Codex의 /usage나 ChatGPT의 사용량 설정에서 써요. 쓴 뒤에는 한도를 기다리는 에이전트 하나에서 지금 재시도를 눌러 주세요.";

#[cfg(test)]
#[path = "codex_limits_tests.rs"]
mod tests;
