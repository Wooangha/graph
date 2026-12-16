//! Opens checked web destinations and presents remote-loopback and browser failures.

use gpui::Context;

use crate::machines::MachineId;

use super::GraphEditor;
use super::links::{check_web_url, is_local_address};
use super::remote_panel::open_url_in_browser;
use super::toast::{Severity, ToastAction, ToastSpec};

fn needs_local_warning(remote: bool, url: &str) -> bool {
    remote && is_local_address(url)
}

fn browser_failure(url: &str, error: &str) -> ToastSpec {
    ToastSpec::new(Severity::Error, "브라우저를 열지 못했어요.")
        .with_key("web-browser-failure")
        .with_details(error.replace(url, "").trim())
        .with_action("주소 복사", ToastAction::Copy(url.to_string()))
}

fn checked_destination(raw: &str) -> Result<String, ToastSpec> {
    check_web_url(raw).ok_or_else(|| browser_failure(raw, "허용되지 않는 주소예요."))
}

impl GraphEditor {
    pub(super) fn open_web_link(&mut self, raw: &str, confirmed: bool, cx: &mut Context<Self>) {
        let url = match checked_destination(raw) {
            Ok(url) => url,
            Err(spec) => {
                self.notice_spec(spec);
                cx.notify();
                return;
            }
        };
        if !confirmed && needs_local_warning(matches!(self.active_machine, MachineId::Remote(_)), &url) {
            let machine = self.machine(&self.active_machine).map(|m| m.label()).unwrap_or_default();
            self.notice_spec(
                ToastSpec::new(Severity::Warn, format!("{machine}의 주소라 이 컴퓨터에서는 다른 곳이 열릴 수 있어요."))
                    .with_key("web-remote-local-address")
                    .with_action("그래도 열기", ToastAction::OpenUrlConfirmed(url.clone()))
                    .with_action("주소 복사", ToastAction::Copy(url)),
            );
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let open = url.clone();
            let result = cx.background_executor().spawn(async move { open_url_in_browser(&open) }).await;
            if let Err(error) = result {
                this.update(cx, |this, cx| {
                    this.notice_spec(browser_failure(&url, &format!("{error:#}")));
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::toast::ToastStack;
    use super::*;
    use std::time::Instant;

    #[test]
    fn only_remote_graphs_warn_before_opening_local_addresses() {
        for remote in [false, true] {
            assert_eq!(needs_local_warning(remote, "http://localhost:3000/"), remote);
            assert_eq!(needs_local_warning(remote, "http://127.0.0.1/"), remote);
            assert!(!needs_local_warning(remote, "https://example.com/"));
        }
    }

    #[test]
    fn invalid_addresses_produce_a_keyed_error_without_disclosing_the_address() {
        let raw = "javascript:alert('secret')";
        let spec = checked_destination(raw).unwrap_err();
        assert_eq!(spec.severity, Severity::Error);
        assert_eq!(spec.key.as_deref(), Some("web-browser-failure"));
        assert_eq!(spec.message, "브라우저를 열지 못했어요.");
        assert_eq!(spec.details.as_deref(), Some("허용되지 않는 주소예요."));
        assert!(!spec.message.contains(raw));
        assert!(!spec.details.as_ref().unwrap().contains(raw));
        assert_eq!(spec.actions, vec![("주소 복사".into(), ToastAction::Copy(raw.into()))]);
    }

    #[test]
    fn browser_failures_redact_urls_and_replace_one_keyed_alert() {
        let url = "https://a.com/?token=secret";
        let spec = browser_failure(url, &format!("cannot open {url}: unavailable"));
        assert_eq!(spec.message, "브라우저를 열지 못했어요.");
        assert!(!spec.details.as_ref().unwrap().contains(url));
        let mut stack = ToastStack::default();
        stack.push_spec(spec, Instant::now());
        let id = stack.items[0].id;
        stack.push_spec(browser_failure("https://b.com/", "unavailable"), Instant::now());
        assert_eq!(stack.items.len(), 1);
        assert_eq!(stack.items[0].id, id);
        assert_eq!(stack.items[0].severity, Severity::Error);
        assert_eq!(stack.items[0].actions, vec![("주소 복사".into(), ToastAction::Copy("https://b.com/".into()))]);
    }
}
