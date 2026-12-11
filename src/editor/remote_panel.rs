//! Settings card for reaching this PC's always-on backend from another machine.

use std::process::{Command, Stdio};

use anyhow::bail;
use gpui::{AnyElement, ClickEvent, Context, FontWeight, SharedString, div, prelude::*, px, relative, rgb};

use super::GraphEditor;
use super::components::{card, copy_button, ghost, section_label};
use super::theme::{ACCENT, BORDER, CODE_BG, MUTED, TEXT, alpha};

fn mask_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() <= 12 {
        return "••••••••".to_string();
    }
    let head: String = chars[..6].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••••••{tail}")
}

fn validate_browser_url(url: &str) -> anyhow::Result<()> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        bail!("지원하지 않는 URL 형식이에요");
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("URL에 허용되지 않는 문자가 포함되어 있어요");
    }
    Ok(())
}

fn open_url_in_browser(url: &str) -> anyhow::Result<()> {
    validate_browser_url(url)?;
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(())
    }
}

fn local_ssh_target() -> String {
    let env_value = |keys: [&str; 2], fallback: &str| {
        keys.into_iter()
            .filter_map(|key| std::env::var(key).ok())
            .map(|value| value.trim().to_string())
            .find(|value| !value.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    let user = env_value(["USERNAME", "USER"], "user");
    let host = env_value(["COMPUTERNAME", "HOSTNAME"], "hostname");
    format!("{user}@{host}")
}

impl GraphEditor {
    /// Local connection details stay local even while this window shows a remote machine.
    pub(super) fn render_local_remote_access_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let backend = self.local_backend();
        let target = local_ssh_target();
        let command = format!("ai-graph --remote {target}");
        let command_copy = command.clone();
        let token = backend.info.token.clone();
        let token_shown = if self.show_local_token { token.clone() } else { mask_token(&token) };
        let url = backend.client.web_url();
        let url_copy = url.clone();
        let url_shown = if self.show_local_token {
            url.clone()
        } else {
            format!("http://127.0.0.1:{}/?token={}", backend.info.port, mask_token(&token))
        };
        let label = |text: &'static str| {
            div().text_xs().font_weight(FontWeight::MEDIUM).text_color(rgb(MUTED)).child(text)
        };

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(section_label("이 PC에 원격 접속"))
            .child(
                card()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(label("다른 PC에서 실행"))
                                    .child(div().flex_1())
                                    .child(
                                        copy_button("local-access-copy-command", self.copied_key.as_deref() == Some("local-access-command"))
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                this.copy_text("local-access-command".into(), command_copy.clone(), cx);
                                            })),
                                    ),
                            )
                            .child(mono_box(command))
                            .child(
                                div()
                                    .text_xs()
                                    .line_height(relative(1.45))
                                    .text_color(rgb(MUTED))
                                    .child(format!("다른 PC의 왼쪽 사이드바 '+ 머신'에 {target}를 입력해도 돼요. SSH 서버(OpenSSH)가 켜져 있어야 해요.")),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(label("웹 콘솔 URL"))
                                    .child(div().flex_1())
                                    .child(
                                        copy_button("local-access-copy-url", self.copied_key.as_deref() == Some("local-access-url"))
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                this.copy_text("local-access-url".into(), url_copy.clone(), cx);
                                            })),
                                    )
                                    .child(
                                        ghost("local-access-open-url")
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .px_2()
                                            .py_0p5()
                                            .border_1()
                                            .border_color(alpha(ACCENT, 0x66))
                                            .text_size(px(11.))
                                            .text_color(rgb(ACCENT))
                                            .child("↗ 브라우저")
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                if let Err(e) = open_url_in_browser(&url) {
                                                    this.notice(format!("브라우저를 열지 못했어요: {e:#}"));
                                                    cx.notify();
                                                }
                                            })),
                                    ),
                            )
                            .child(mono_box(url_shown)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(label("접속 토큰"))
                                    .child(div().flex_1())
                                    .child(
                                        ghost("local-access-token-toggle")
                                            .flex_none()
                                            .px_2()
                                            .py_0p5()
                                            .text_size(px(11.))
                                            .child(if self.show_local_token { "숨기기" } else { "보기" })
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.show_local_token = !this.show_local_token;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        copy_button("local-access-copy-token", self.copied_key.as_deref() == Some("local-access-token"))
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                this.copy_text("local-access-token".into(), token.clone(), cx);
                                            })),
                                    ),
                            )
                            .child(mono_box(token_shown)),
                    ),
            )
            .into_any_element()
    }
}

fn mono_box(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .w_full()
        .min_w_0()
        .px_2p5()
        .py_1p5()
        .rounded_md()
        .bg(rgb(CODE_BG))
        .border_1()
        .border_color(rgb(BORDER))
        .font_family("Consolas")
        .text_xs()
        .text_color(rgb(TEXT))
        .overflow_hidden()
        .child(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_tokens_safely() {
        assert_eq!(mask_token("short"), "••••••••");
        assert_eq!(mask_token("0123456789abcdef0123456789abcdef"), "012345••••••••cdef");
    }

    #[test]
    fn validates_browser_urls() {
        assert!(validate_browser_url("http://127.0.0.1:7878/?token=abcd").is_ok());
        assert!(validate_browser_url("https://example.com").is_ok());
        assert!(validate_browser_url("file:///C:/Windows/calc.exe").is_err());
        assert!(validate_browser_url("http://127.0.0.1:7878/ & calc").is_err());
    }
}
