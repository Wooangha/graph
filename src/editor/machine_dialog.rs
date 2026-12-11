//! The add/edit machine dialog: one SSH field that takes whatever the user has (an alias, a
//! `user@host:port`, an `ssh://` URL or a whole pasted `ssh` command), suggestions from
//! `~/.ssh/config` and `~/.ssh`, a connection test with live steps, and plain-language
//! diagnosis with one-click fixes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton,
    PathPromptOptions, SharedString, Subscription, Window, div, prelude::*, px, relative, rgb,
};

use crate::machines::{
    self, ConnState, ConnectStep, DiagnosisKind, MachineCfg, MachineId, ManualEndpoint, SshAgentStatus, SshConfigEntry,
};
use crate::text_input::{Changed, Submit, TextInput};

use super::GraphEditor;
use super::components::{copy_button, ghost};
use super::theme::{ACCENT, AMBER, BG, BORDER, BORDER_STRONG, FAINT, GREEN, MUTED, PANEL, RED, TEXT, alpha};

/// The dialog's text fields as typed, before they become a [`MachineCfg`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Fields {
    target: String,
    label: String,
    ssh_port: String,
    identity: String,
    proxy_jump: String,
    remote_cmd: String,
    manual_port: String,
    manual_token: String,
}

/// How to start ssh-agent here, and where to type it.
#[cfg(windows)]
const AGENT_START: &str = "Get-Service ssh-agent | Set-Service -StartupType Automatic; Start-Service ssh-agent";
#[cfg(windows)]
const AGENT_WHERE: &str = "(관리자 PowerShell에서 한 번)";
#[cfg(not(windows))]
const AGENT_START: &str = "eval \"$(ssh-agent -s)\"";
#[cfg(not(windows))]
const AGENT_WHERE: &str = "(터미널에서; 로그인 셸 설정에 넣으면 매번 켜져요)";

/// `~/x` as a path under the home folder (key paths are often written that way).
fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(|h| PathBuf::from(h).join(rest))
            .unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    }
}

/// A saved config as dialog fields. Every setting has its own field, so opening and saving
/// without changes gives back the same config (an IPv6 target keeps its port).
fn fields_from_cfg(cfg: &MachineCfg) -> Fields {
    let manual = cfg.manual.clone();
    Fields {
        target: cfg.target.clone(),
        label: if cfg.label == cfg.target { String::new() } else { cfg.label.clone() },
        ssh_port: cfg.ssh_port.map(|p| p.to_string()).unwrap_or_default(),
        identity: cfg.identity_file.clone().unwrap_or_default(),
        proxy_jump: cfg.proxy_jump.clone().unwrap_or_default(),
        remote_cmd: cfg.remote_cmd.clone().unwrap_or_default(),
        manual_port: manual.as_ref().map(|m| m.port.to_string()).unwrap_or_default(),
        manual_token: manual.map(|m| m.token).unwrap_or_default(),
    }
}

/// The fields as a config on top of `base` (which keeps the id and other saved settings).
/// A pasted command's port and key fill in only what the dedicated fields leave empty.
fn cfg_from_fields(base: &MachineCfg, f: &Fields) -> Result<MachineCfg, String> {
    let raw = f.target.trim();
    if raw.is_empty() {
        return Err("SSH 대상을 입력하세요 (예: workbox, user@host, ssh -p 2222 user@host).".into());
    }
    let parsed = machines::parse_ssh_input(raw);
    let target = if parsed.target.trim().is_empty() { raw.to_string() } else { parsed.target.clone() };
    let port_text = f.ssh_port.trim();
    let ssh_port = if port_text.is_empty() {
        parsed.ssh_port
    } else {
        Some(port_text.parse::<u16>().ok().filter(|p| *p > 0).ok_or("SSH 포트는 1~65535 사이 숫자예요.")?)
    };
    let opt = |s: &str| Some(s.trim().to_string()).filter(|s| !s.is_empty());
    let manual = match (opt(&f.manual_port), opt(&f.manual_token)) {
        (None, None) => None,
        (Some(p), Some(token)) => Some(ManualEndpoint {
            port: p.parse::<u16>().ok().filter(|p| *p > 0).ok_or("수동 포트는 1~65535 사이 숫자예요.")?,
            token,
        }),
        _ => return Err("수동 연결은 포트와 토큰을 모두 입력해야 해요.".into()),
    };
    let label = opt(&f.label).unwrap_or_else(|| target.clone());
    Ok(MachineCfg {
        label,
        target,
        ssh_port,
        identity_file: opt(&f.identity).or(parsed.identity_file),
        proxy_jump: opt(&f.proxy_jump).or(parsed.proxy_jump),
        remote_cmd: opt(&f.remote_cmd),
        manual,
        ..base.clone()
    })
}

/// The chosen key and ssh-agent, checked in the background.
struct KeyCheck {
    key: String,
    encrypted: bool,
    agent: SshAgentStatus,
}

/// What the connection test is doing.
enum TestState {
    Idle,
    Running { step: Arc<Mutex<Option<ConnectStep>>>, cancel: Arc<AtomicBool> },
    Passed(String),
    Failed(ConnState),
}

pub(super) struct MachineDialog {
    /// The machine being edited, or `None` when adding one.
    editing: Option<MachineId>,
    base: MachineCfg,
    target: Entity<TextInput>,
    label: Entity<TextInput>,
    ssh_port: Entity<TextInput>,
    identity: Entity<TextInput>,
    proxy_jump: Entity<TextInput>,
    remote_cmd: Entity<TextInput>,
    manual_port: Entity<TextInput>,
    manual_token: Entity<TextInput>,
    advanced: bool,
    error: Option<String>,
    hosts: Vec<SshConfigEntry>,
    keys: Vec<PathBuf>,
    test: TestState,
    /// Bumped per test so a stale answer is ignored.
    test_gen: u64,
    show_raw: bool,
    /// Whether the chosen key is locked and whether ssh-agent can hold it.
    key_check: Option<KeyCheck>,
    key_check_gen: u64,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl MachineDialog {
    /// Kills a running connection test's `ssh`.
    fn stop_test(&self) {
        if let TestState::Running { cancel, .. } = &self.test {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    fn fields(&self, cx: &gpui::App) -> Fields {
        let t = |e: &Entity<TextInput>| e.read(cx).text().to_string();
        Fields {
            target: t(&self.target),
            label: t(&self.label),
            ssh_port: t(&self.ssh_port),
            identity: t(&self.identity),
            proxy_jump: t(&self.proxy_jump),
            remote_cmd: t(&self.remote_cmd),
            manual_port: t(&self.manual_port),
            manual_token: t(&self.manual_token),
        }
    }
}

impl GraphEditor {
    pub(super) fn open_machine_dialog(
        &mut self,
        editing: Option<MachineId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base = editing
            .as_ref()
            .and_then(|id| self.machine(id))
            .filter(|m| !m.is_local())
            .map(|m| m.cfg.clone())
            .unwrap_or_default();
        let editing = editing.filter(|id| *id != MachineId::Local && self.machine(id).is_some());
        let f = if editing.is_some() { fields_from_cfg(&base) } else { Fields::default() };
        let input = |v: &str, placeholder: &str, cx: &mut Context<Self>| {
            let v = v.to_string();
            cx.new(|cx| TextInput::new(cx, v, placeholder))
        };
        let target = input(&f.target, "workbox · user@host:2222 · ssh -p 2222 -i ~/.ssh/key user@host", cx);
        let label = input(&f.label, "비우면 SSH 대상 그대로", cx);
        let ssh_port = input(&f.ssh_port, "22", cx);
        let identity = input(&f.identity, "~/.ssh/id_ed25519 (비우면 ssh 기본값)", cx);
        let proxy_jump = input(&f.proxy_jump, "bastion · user@jump:2222 (비우면 직접 연결)", cx);
        let remote_cmd = input(&f.remote_cmd, "ai-graph (PATH에 없으면 전체 경로)", cx);
        let manual_port = input(&f.manual_port, "원격 데몬 포트", cx);
        let manual_token = input(&f.manual_token, "접속 토큰", cx);
        let mut subs: Vec<Subscription> =
            [&target, &label, &ssh_port, &identity, &proxy_jump, &remote_cmd, &manual_port, &manual_token]
                .into_iter()
                .map(|i| {
                    cx.subscribe_in(i, window, |this: &mut Self, _, _: &Submit, w, cx| {
                        this.submit_machine_dialog(w, cx)
                    })
                })
                .collect();
        // A key path typed by hand is checked too (once typing pauses).
        subs.push(cx.subscribe(&identity, |this: &mut Self, _, _: &Changed, cx| this.refresh_key_check(cx)));
        let advanced =
            !f.ssh_port.is_empty() || !f.proxy_jump.is_empty() || !f.remote_cmd.is_empty() || !f.manual_port.is_empty();
        window.focus(&target.focus_handle(cx));
        self.machine_dialog = Some(MachineDialog {
            editing,
            base,
            target,
            label,
            ssh_port,
            identity,
            proxy_jump,
            remote_cmd,
            manual_port,
            manual_token,
            advanced,
            error: None,
            hosts: machines::ssh_config_entries(),
            keys: machines::local_ssh_keys(),
            test: TestState::Idle,
            test_gen: 0,
            show_raw: false,
            key_check: None,
            key_check_gen: 0,
            focus: cx.focus_handle(),
            _subs: subs,
        });
        self.refresh_key_check(cx);
        cx.notify();
    }

    /// Where focus belongs while the dialog is open (its SSH field).
    pub(super) fn machine_dialog_focus(&self, cx: &gpui::App) -> Option<FocusHandle> {
        self.machine_dialog.as_ref().map(|d| d.target.focus_handle(cx))
    }

    pub(super) fn close_machine_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.machine_dialog.take() {
            d.stop_test();
        }
        window.focus(&self.focus);
        cx.notify();
    }

    /// The form as a config, or the reason shown under the form.
    fn dialog_cfg(&mut self, cx: &mut Context<Self>) -> Option<MachineCfg> {
        let d = self.machine_dialog.as_mut()?;
        let fields = d.fields(cx);
        match cfg_from_fields(&d.base, &fields) {
            Ok(c) => {
                d.error = None;
                Some(c)
            }
            Err(e) => {
                d.error = Some(e);
                cx.notify();
                None
            }
        }
    }

    /// "저장하고 연결".
    fn submit_machine_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cfg) = self.dialog_cfg(cx) else { return };
        let label = if cfg.label.is_empty() { cfg.target.clone() } else { cfg.label.clone() };
        let id = self.save_machine_cfg(cfg, cx);
        self.close_machine_dialog(window, cx);
        self.notice(format!("{label}에 연결하는 중이에요."));
        self.open_graph(id, None, cx);
    }

    /// "연결 테스트": the whole bootstrap with the form's settings, then the tunnel is closed.
    fn test_machine_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(cfg) = self.dialog_cfg(cx) else { return };
        let Some(d) = self.machine_dialog.as_mut() else { return };
        d.test_gen += 1;
        let test_id = d.test_gen;
        let step = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        d.stop_test();
        d.test = TestState::Running { step: step.clone(), cancel: cancel.clone() };
        let label = if cfg.label.trim().is_empty() { cfg.target.clone() } else { cfg.label.clone() };
        let askpass = self.askpass.as_ref().map(|a| a.env().with_machine(label));
        d.show_raw = false;
        cx.notify();
        // Redraw while it runs so the steps show up.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let running = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        this.machine_dialog
                            .as_ref()
                            .is_some_and(|d| d.test_gen == test_id && matches!(d.test, TestState::Running { .. }))
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let got = cx
                .background_executor()
                .spawn(async move {
                    let on_step = |s| *step.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
                    machines::bootstrap_with_options(&cfg, on_step, askpass.as_ref(), Some(&cancel)).map(
                        |(_backend, tunnel, info, found)| {
                            tunnel.stop();
                            (info, found)
                        },
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(d) = this.machine_dialog.as_mut().filter(|d| d.test_gen == test_id) else { return };
                d.test = match got {
                    Ok((info, found)) => {
                        if let Some(cmd) = found
                            && d.remote_cmd.read(cx).text().trim().is_empty()
                        {
                            d.remote_cmd.update(cx, |t, cx| t.set_text(cmd, cx));
                        }
                        let os = if info.os.is_empty() { "알 수 없는 OS".to_string() } else { info.os.clone() };
                        let ver = if info.proto_mismatch() { " · 버전이 달라요" } else { "" };
                        TestState::Passed(format!("연결됨 · {os}{ver}"))
                    }
                    Err(state) => TestState::Failed(state),
                };
                // A refused login is often the key or ssh-agent: look again.
                if matches!(d.test, TestState::Failed(ConnState::AuthErr(_))) {
                    this.refresh_key_check(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// "테스트 중지".
    fn stop_dialog_test(&mut self, cx: &mut Context<Self>) {
        if let Some(d) = self.machine_dialog.as_mut() {
            d.stop_test();
            d.test_gen += 1;
            d.test = TestState::Idle;
        }
        cx.notify();
    }

    /// Looks at the chosen key (locked with a passphrase?) and ssh-agent, off the UI thread.
    fn refresh_key_check(&mut self, cx: &mut Context<Self>) {
        let Some(d) = self.machine_dialog.as_mut() else { return };
        d.key_check_gen += 1;
        let check = d.key_check_gen;
        cx.spawn(async move |this, cx| {
            // Typing settles first; then only the latest request runs (it starts `ssh-add`).
            cx.background_executor().timer(Duration::from_millis(350)).await;
            let Ok(Some(key)) = this.update(cx, |this, cx| {
                this.machine_dialog
                    .as_ref()
                    .filter(|d| d.key_check_gen == check)
                    .map(|d| d.identity.read(cx).text().trim().to_string())
            }) else {
                return;
            };
            let k = key.clone();
            let (encrypted, agent) = cx
                .background_executor()
                .spawn(async move {
                    let encrypted = !k.is_empty() && machines::is_encrypted_ssh_key(&expand_home(&k));
                    (encrypted, machines::check_ssh_agent())
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(d) = this.machine_dialog.as_mut().filter(|d| d.key_check_gen == check) {
                    d.key_check = Some(KeyCheck { key, encrypted, agent });
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// What to say about the key and ssh-agent, with commands to copy.
    fn render_key_advice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.machine_dialog.as_ref()?;
        let k = d.key_check.as_ref()?;
        let auth_failed = self.dialog_failure().is_some_and(|s| matches!(s, ConnState::AuthErr(_)));
        let quoted = format!("\"{}\"", k.key);
        let start_agent = AGENT_START.to_string();
        let (text, cmds): (String, Vec<(&'static str, String)>) = match (&k.agent, k.encrypted) {
            (SshAgentStatus::Stopped, true) => (
                format!("이 키는 암호로 잠겨 있어요. 연결할 때마다 암호를 물어봐요. 한 번만 입력하려면 ssh-agent를 켜고{AGENT_WHERE} 키를 등록하세요."),
                vec![
                    ("md-cmd-agent", start_agent),
                    ("md-cmd-add", format!("ssh-add {quoted}")),
                ],
            ),
            (SshAgentStatus::Running { key_count: 0 }, true) => (
                "이 키는 암호로 잠겨 있고 ssh-agent에 등록되어 있지 않아요. 등록하면 암호를 다시 묻지 않아요.".into(),
                vec![("md-cmd-add", format!("ssh-add {quoted}"))],
            ),
            (SshAgentStatus::Stopped, false) if auth_failed => (
                "ssh-agent가 꺼져 있어요. 키를 ssh-agent로만 쓰고 있었다면 위 키 파일을 직접 고르거나 ssh-agent를 켜세요.".into(),
                vec![("md-cmd-agent", start_agent)],
            ),
            (_, true) => ("이 키는 암호로 잠겨 있어요. 연결할 때 암호를 물어봐요.".into(), vec![]),
            _ => return None,
        };
        let copied = self.copied_key.clone();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded_md()
                .bg(alpha(AMBER, 0x12))
                .border_1()
                .border_color(alpha(AMBER, 0x44))
                .child(div().text_xs().line_height(relative(1.45)).text_color(rgb(TEXT)).child(text))
                .children(cmds.into_iter().map(|(key, cmd)| {
                    let c = cmd.clone();
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(rgb(BG))
                                .font_family("Consolas")
                                .text_size(px(11.))
                                .text_color(rgb(MUTED))
                                .child(cmd),
                        )
                        .child(copy_button(key, copied.as_deref() == Some(key)).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.copy_text(key.into(), c.clone(), cx);
                            },
                        )))
                }))
                .into_any_element(),
        )
    }

    /// The failure to explain: the test's, or the edited machine's current one.
    fn dialog_failure(&self) -> Option<ConnState> {
        let d = self.machine_dialog.as_ref()?;
        match &d.test {
            TestState::Failed(s) => Some(s.clone()),
            TestState::Idle => d.editing.as_ref().and_then(|id| self.machine(id)).map(|m| m.state.clone()),
            _ => None,
        }
    }

    /// "비밀번호 1회로 SSH 키 등록": makes a key here if there is none, then runs the remote
    /// half in the drawer, where the user types the password once.
    fn setup_key_from_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut cfg) = self.dialog_cfg(cx) else { return };
        let (key, pubkey) = match machines::ensure_local_ssh_key() {
            Ok(k) => k,
            Err(e) => {
                self.notice_error(format!("SSH 키를 만들지 못했어요: {e:#}"));
                cx.notify();
                return;
            }
        };
        if cfg.identity_file.is_none() {
            let path = key.display().to_string();
            cfg.identity_file = Some(path.clone());
            if let Some(d) = &self.machine_dialog {
                d.identity.update(cx, |t, cx| t.set_text(path, cx));
            }
        }
        let label = if cfg.label.is_empty() { cfg.target.clone() } else { cfg.label.clone() };
        // The dialog makes way for the drawer, where the password is typed; the drawer's
        // "연결" button takes it from there.
        if let Some(d) = self.machine_dialog.take() {
            d.stop_test();
        }
        self.setup_connect = Some(cfg.clone());
        self.run_ssh_setup_in_terminal(
            cfg,
            machines::key_setup_remote_command(&pubkey),
            format!("{label} 키 등록"),
            window,
            cx,
        );
    }

    /// "연결" on the key setup drawer: save the machine (with the new key) and connect.
    pub(super) fn finish_key_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.setup_terminal = None;
        window.focus(&self.focus);
        let Some(cfg) = self.setup_connect.take() else { return };
        let id = self.save_machine_cfg(cfg, cx);
        self.open_graph(id, None, cx);
    }

    fn reset_host_key_from_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(cfg) = self.dialog_cfg(cx) else { return };
        match machines::remove_known_host(&cfg) {
            Ok(()) => {
                self.notice("저장된 호스트 키를 지웠어요. 다시 연결하면 새 키를 받아요.");
                self.test_machine_dialog(cx);
            }
            Err(e) => self.notice_error(format!("호스트 키를 지우지 못했어요: {e:#}")),
        }
        cx.notify();
    }

    fn install_from_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cfg) = self.dialog_cfg(cx) else { return };
        let id = match self.machine_dialog.as_ref().and_then(|d| d.editing.clone()) {
            Some(id) => id,
            None => self.save_machine_cfg(cfg, cx),
        };
        self.close_machine_dialog(window, cx);
        // A saved machine that just failed is in `NotInstalled`, which install starts from.
        self.install_remote_machine(&id, cx);
    }

    fn pick_dialog_key_file(&mut self, cx: &mut Context<Self>) {
        let rx =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                if let Some(d) = &this.machine_dialog {
                    d.identity.update(cx, |t, cx| t.set_text(path.display().to_string(), cx));
                }
                this.refresh_key_check(cx);
            })
            .ok();
        })
        .detach();
    }

    fn machine_dialog_key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if e.keystroke.key == "escape" {
            cx.stop_propagation();
            self.close_machine_dialog(window, cx);
        }
    }

    pub(super) fn render_machine_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let d = self.machine_dialog.as_ref()?;
        let fields = d.fields(cx);
        let parsed = machines::parse_ssh_input(&fields.target);
        let field = |label: &'static str, input: &Entity<TextInput>| {
            div().flex().flex_col().gap_1().child(div().text_xs().text_color(rgb(MUTED)).child(label)).child(
                div()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_sm()
                    .text_color(rgb(TEXT))
                    .child(input.clone()),
            )
        };
        let chip = |id: SharedString, text: String, sub: Option<String>, on: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py(px(2.))
                .rounded_full()
                .border_1()
                .border_color(if on { alpha(ACCENT, 0xaa) } else { rgb(BORDER) })
                .bg(if on { alpha(ACCENT, 0x1c) } else { alpha(ACCENT, 0x00) })
                .text_xs()
                .text_color(rgb(if on { TEXT } else { MUTED }))
                .cursor_pointer()
                .hover(|s| s.border_color(rgb(ACCENT)).text_color(rgb(TEXT)))
                .child(text)
                .children(sub.map(|s| div().text_size(px(10.5)).text_color(rgb(FAINT)).child(s)))
        };
        let button = |id: &'static str, text: &'static str, color: u32| {
            ghost(id)
                .child(text)
                .flex_none()
                .text_xs()
                .border_1()
                .border_color(alpha(color, 0x88))
                .text_color(rgb(color))
        };

        // What the SSH field will connect to, once parsed.
        let preview = (!fields.target.trim().is_empty() && !parsed.target.is_empty()).then(|| {
            let port = if fields.ssh_port.trim().is_empty() {
                parsed.ssh_port.map(|p| p.to_string())
            } else {
                Some(fields.ssh_port.trim().to_string())
            };
            let key =
                Some(fields.identity.trim().to_string()).filter(|k| !k.is_empty()).or(parsed.identity_file.clone());
            let mut parts = vec![format!("대상 {}", parsed.target)];
            if let Some(p) = port {
                parts.push(format!("포트 {p}"));
            }
            if let Some(k) = key {
                parts.push(format!("키 {}", k.rsplit(['/', '\\']).next().unwrap_or(&k)));
            }
            div().text_size(px(11.)).text_color(rgb(FAINT)).child(format!("→ {}", parts.join(" · ")))
        });

        let host_chips = (!d.hosts.is_empty()).then(|| {
            div().flex().flex_wrap().gap_1().children(d.hosts.iter().take(16).enumerate().map(|(i, h)| {
                let alias = h.alias.clone();
                let detail = {
                    let mut s = String::new();
                    if let Some(u) = &h.user {
                        s.push_str(&format!("{u}@"));
                    }
                    s.push_str(h.hostname.as_deref().unwrap_or(""));
                    if let Some(p) = h.port {
                        s.push_str(&format!(":{p}"));
                    }
                    Some(s).filter(|s| !s.is_empty() && *s != alias)
                };
                let on = fields.target.trim() == alias;
                chip(SharedString::from(format!("md-host-{i}")), alias.clone(), detail, on).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        if let Some(d) = &this.machine_dialog {
                            let a = alias.clone();
                            d.target.update(cx, |t, cx| t.set_text(a, cx));
                        }
                    },
                ))
            }))
        });

        let chosen_key = fields.identity.trim().to_string();
        let key_chips = div()
            .flex()
            .flex_wrap()
            .gap_1()
            .children(d.keys.iter().take(8).enumerate().map(|(i, k)| {
                let path = k.display().to_string();
                let name = k.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
                let on = chosen_key == path;
                chip(SharedString::from(format!("md-key-{i}")), name, None, on).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        if let Some(d) = &this.machine_dialog {
                            let v = if on { String::new() } else { path.clone() };
                            d.identity.update(cx, |t, cx| t.set_text(v, cx));
                        }
                        this.refresh_key_check(cx);
                    },
                ))
            }))
            .child(
                chip("md-key-browse".into(), "찾아보기…".into(), None, false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_dialog_key_file(cx))),
            );

        let advanced = d.advanced.then(|| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().w(px(120.)).child(field("SSH 포트", &d.ssh_port)))
                        .child(div().flex_1().child(field("원격 명령", &d.remote_cmd))),
                )
                .child(field("경유 서버 (ProxyJump)", &d.proxy_jump))
                .child(
                    div()
                        .text_xs()
                        .text_color(rgb(FAINT))
                        .child("수동 연결 — 원격 데몬의 포트와 토큰을 직접 아는 경우에만 (자동 설정 대신)"),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().w(px(120.)).child(field("포트", &d.manual_port)))
                        .child(div().flex_1().child(field("토큰", &d.manual_token))),
                )
        });

        // Live state: the test, or the edited machine's connection.
        let status = match &d.test {
            TestState::Running { step, .. } => {
                let s = step.lock().unwrap_or_else(|e| e.into_inner()).clone();
                Some((AMBER, format!("◐ {}", s.map_or("연결 준비 중…", |s| s.label()))))
            }
            TestState::Passed(msg) => Some((GREEN, format!("✓ {msg}"))),
            _ => d.editing.as_ref().and_then(|id| self.machine(id)).and_then(|m| match &m.state {
                ConnState::Connecting => {
                    Some((AMBER, format!("◐ {}", m.step.as_ref().map_or("연결 중…", |s| s.label()))))
                }
                ConnState::Installing => Some((ACCENT, "◐ ai-graph 설치 중…".to_string())),
                ConnState::Connected { remote_os, .. } => Some((GREEN, format!("● 연결됨 · {remote_os}"))),
                _ => None,
            }),
        };

        let diagnosis = self.dialog_failure().and_then(|s| machines::diagnose_ssh_error(&s)).map(|diag| {
            let raw = diag.raw.clone();
            let mut actions = div().flex().flex_wrap().gap_1p5();
            match diag.kind {
                DiagnosisKind::Auth => {
                    actions =
                        actions
                            .child(button("md-fix-key", "터미널에서 SSH 키 등록 (비밀번호 1회)", ACCENT).on_click(
                                cx.listener(|this, _: &ClickEvent, w, cx| this.setup_key_from_dialog(w, cx)),
                            ));
                }
                DiagnosisKind::HostKeyChanged => {
                    actions = actions.child(
                        button("md-fix-hostkey", "호스트 키 초기화", AMBER)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset_host_key_from_dialog(cx))),
                    );
                }
                DiagnosisKind::NotInstalled => {
                    actions = actions.child(
                        button("md-fix-install", "원격에 자동 설치", ACCENT)
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.install_from_dialog(w, cx))),
                    );
                }
                DiagnosisKind::Unreachable | DiagnosisKind::Other => {}
            }
            actions = actions.child(
                button("md-fix-retry", "다시 시도", MUTED)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.test_machine_dialog(cx))),
            );
            let copied = self.copied_key.as_deref() == Some("md-raw");
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .p_3()
                .rounded_md()
                .bg(alpha(RED, 0x14))
                .border_1()
                .border_color(alpha(RED, 0x55))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(RED)).child(diag.title))
                .child(div().text_xs().line_height(relative(1.45)).text_color(rgb(TEXT)).child(diag.hint))
                .child(actions)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id("md-raw-toggle")
                                .text_xs()
                                .text_color(rgb(FAINT))
                                .cursor_pointer()
                                .hover(|s| s.text_color(rgb(TEXT)))
                                .child(if d.show_raw { "▾ 자세히" } else { "▸ 자세히" })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    if let Some(d) = this.machine_dialog.as_mut() {
                                        d.show_raw = !d.show_raw;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(div().flex_1())
                        .child(copy_button("md-raw-copy", copied).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.copy_text("md-raw".into(), raw.clone(), cx);
                            },
                        ))),
                )
                .when(d.show_raw, |el| {
                    el.child(
                        div()
                            .id("md-raw")
                            .max_h(px(140.))
                            .overflow_y_scroll()
                            .p_2()
                            .rounded_sm()
                            .bg(rgb(BG))
                            .font_family("Consolas")
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(diag.raw),
                    )
                })
        });

        let title = if d.editing.is_some() { "머신 편집" } else { "머신 추가" };
        let testing = matches!(d.test, TestState::Running { .. });
        let card = div()
            .id("machine-dialog")
            .w(px(580.))
            .max_h(relative(0.9))
            .flex()
            .flex_col()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER_STRONG))
            .shadow_md()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .child(div().text_sm().font_weight(FontWeight::BOLD).text_color(rgb(TEXT)).child(title))
                    .child(div().flex_1())
                    .child(
                        ghost("md-close")
                            .px_2()
                            .child("×")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.close_machine_dialog(w, cx))),
                    ),
            )
            .child(
                div()
                    .id("md-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .py_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field("SSH 대상 — 별칭, user@host:port, ssh:// 주소, ssh 명령 무엇이든", &d.target))
                            .children(preview),
                    )
                    .children(host_chips.map(|c| {
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(div().text_xs().text_color(rgb(FAINT)).child("~/.ssh/config"))
                            .child(c)
                    }))
                    .child(field("이름", &d.label))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(field("키 파일", &d.identity))
                            .child(key_chips)
                            .children(self.render_key_advice(cx)),
                    )
                    .child(
                        div()
                            .id("md-adv")
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(TEXT)))
                            .child(if d.advanced { "▾ 고급" } else { "▸ 고급" })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                if let Some(d) = this.machine_dialog.as_mut() {
                                    d.advanced = !d.advanced;
                                }
                                cx.notify();
                            })),
                    )
                    .children(advanced)
                    .children(status.map(|(c, t)| div().text_sm().text_color(rgb(c)).child(t)))
                    .children(diagnosis)
                    .children(d.error.clone().map(|e| div().text_xs().text_color(rgb(RED)).child(e))),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(rgb(BORDER))
                    .child(
                        ghost("md-test")
                            .text_xs()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .child(if testing { "테스트 중지" } else { "연결 테스트" })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                if testing { this.stop_dialog_test(cx) } else { this.test_machine_dialog(cx) }
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        ghost("md-cancel")
                            .text_xs()
                            .child("취소")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.close_machine_dialog(w, cx))),
                    )
                    .child(
                        ghost("md-save")
                            .text_xs()
                            .bg(alpha(ACCENT, 0x22))
                            .border_1()
                            .border_color(alpha(ACCENT, 0x99))
                            .text_color(rgb(ACCENT))
                            .child("저장하고 연결")
                            .on_click(cx.listener(|this, _: &ClickEvent, w, cx| this.submit_machine_dialog(w, cx))),
                    ),
            );

        Some(
            div()
                .id("machine-dialog-backdrop")
                .absolute()
                .size_full()
                .top_0()
                .left_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(alpha(BG, 0xb0))
                .track_focus(&d.focus)
                .on_key_down(cx.listener(Self::machine_dialog_key_down))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, w, cx| this.close_machine_dialog(w, cx)))
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(target: &str, port: Option<u16>) -> MachineCfg {
        MachineCfg {
            id: "box".into(),
            label: "Box".into(),
            target: target.into(),
            ssh_port: port,
            identity_file: Some("/k/id".into()),
            proxy_jump: Some("bastion".into()),
            remote_cmd: Some("/opt/ai-graph".into()),
            manual: None,
            auto_connect: true,
            collapsed: true,
        }
    }

    #[test]
    fn opening_and_saving_keeps_every_setting_including_an_ipv6_port() {
        for cfg in
            [saved("user@[2001:db8::1]", Some(2222)), saved("user@2001:db8::2", Some(2200)), saved("workbox", None)]
        {
            let back = cfg_from_fields(&cfg, &fields_from_cfg(&cfg)).unwrap();
            assert_eq!(back, cfg);
        }
    }

    #[test]
    fn renaming_only_changes_the_label() {
        let cfg = saved("user@[2001:db8::1]", Some(2222));
        let mut f = fields_from_cfg(&cfg);
        f.label = "New".into();
        let back = cfg_from_fields(&cfg, &f).unwrap();
        assert_eq!(back, MachineCfg { label: "New".into(), ..cfg });
    }

    #[test]
    fn a_pasted_command_fills_port_and_key_unless_set_explicitly() {
        let base = MachineCfg::default();
        let f = Fields { target: "ssh -p 2222 -i ~/.ssh/work user@host".into(), ..Default::default() };
        let c = cfg_from_fields(&base, &f).unwrap();
        assert_eq!(c.target, "user@host");
        assert_eq!(c.ssh_port, Some(2222));
        assert!(c.identity_file.is_some());
        let f = Fields { ssh_port: "2300".into(), ..f };
        assert_eq!(cfg_from_fields(&base, &f).unwrap().ssh_port, Some(2300));
    }

    #[test]
    fn rejects_empty_targets_bad_ports_and_half_manual_endpoints() {
        let base = MachineCfg::default();
        assert!(cfg_from_fields(&base, &Fields::default()).is_err());
        assert!(
            cfg_from_fields(&base, &Fields { target: "h".into(), ssh_port: "0".into(), ..Default::default() }).is_err()
        );
        assert!(
            cfg_from_fields(&base, &Fields { target: "h".into(), manual_port: "9".into(), ..Default::default() })
                .is_err()
        );
    }
}
