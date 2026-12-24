//! Asynchronous remote directory browser modal backed by `Backend::list_dir` (`/api/fs/list`),
//! with folder creation through `Backend::make_dir`/`make_dir_all` (`/api/fs/mkdir`).

use gpui::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton,
    MouseDownEvent, ScrollHandle, Subscription, Window, div, prelude::*, px, relative, rgb,
};

use crate::client::{Backend, DirEntry, DirListing};
use crate::machines::MachineId;
use crate::remote::RemoteApiError;
use crate::text_input::{Submit, TextInput};

use super::GraphEditor;
use super::components::{OneLine, dot, ghost};
use super::theme::{
    ACCENT, BG, BLUE, BORDER, BORDER_STRONG, FAINT, MONO, MUTED, PANEL, RAISED, RED, SURFACE, TEXT, alpha,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FolderPurpose {
    AddWorkspace,
    /// The first-run setup screen's folder for the first graph.
    SetupFolder,
    GraphWorkspace,
    NodeWorkdir(u64),
}

pub(super) struct RemoteFolderPicker {
    /// Whose folders are shown; not always the machine on screen.
    machine: MachineId,
    pub(super) purpose: FolderPurpose,
    pub(super) current_path: String,
    pub(super) listing: Option<DirListing>,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    /// The last load failed because `current_path` does not exist (offer to create it).
    pub(super) missing: bool,
    /// The inline "new folder" row, while open.
    pub(super) new_folder: Option<NewFolderDraft>,
    /// A create request is running (disables the create buttons).
    pub(super) creating: bool,
    pub(super) show_hidden: bool,
    pub(super) path_input: Entity<TextInput>,
    pub(super) selected: usize,
    pub(super) request_gen: u64,
    pub(super) focus: FocusHandle,
    pub(super) scroll: ScrollHandle,
    _sub: Subscription,
}

pub(super) struct NewFolderDraft {
    pub(super) input: Entity<TextInput>,
    pub(super) error: Option<String>,
    _sub: Subscription,
}

/// Client-side check of a new folder name; the backend validates again.
fn new_folder_name_error(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("폴더 이름을 입력해 주세요")
    } else if name == "." || name == ".." {
        Some("`.`이나 `..`는 폴더 이름으로 쓸 수 없어요")
    } else if name.chars().any(|c| matches!(c, '/' | '\\')) {
        Some("폴더 이름에 `/`나 `\\`는 쓸 수 없어요 (한 단계씩 만들어 주세요)")
    } else {
        None
    }
}

fn purpose_title(purpose: FolderPurpose) -> &'static str {
    match purpose {
        FolderPurpose::AddWorkspace => "원격 워크스페이스 추가",
        FolderPurpose::SetupFolder => "원격 작업 폴더 선택",
        FolderPurpose::GraphWorkspace => "원격 그래프 워크스페이스 선택",
        FolderPurpose::NodeWorkdir(_) => "원격 작업 폴더 선택",
    }
}

fn start_path_for(purpose: FolderPurpose, graph_workspace: &str) -> Option<String> {
    match purpose {
        FolderPurpose::AddWorkspace | FolderPurpose::SetupFolder => None,
        FolderPurpose::GraphWorkspace | FolderPurpose::NodeWorkdir(_) => {
            let trimmed = graph_workspace.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
    }
}

fn visible_dirs(dirs: &[DirEntry], show_hidden: bool) -> Vec<&DirEntry> {
    dirs.iter().filter(|entry| show_hidden || !entry.name.starts_with('.')).collect()
}

fn clamp_selection(selected: usize, len: usize) -> usize {
    if len == 0 { 0 } else { selected.min(len - 1) }
}

fn step_selection(selected: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let current = selected.min(len - 1) as isize;
    (current + delta).clamp(0, (len - 1) as isize) as usize
}

impl GraphEditor {
    /// Opens the remote directory browser modal for `purpose` and loads its initial directory off the UI thread.
    pub(super) fn open_remote_folder_picker(
        &mut self,
        machine: MachineId,
        purpose: FolderPurpose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = start_path_for(purpose, &self.graph.workspace);
        let initial_text = initial.clone().unwrap_or_default();
        let path_input = cx.new(|cx| TextInput::new(cx, initial_text, "원격 경로 입력 후 Enter…"));
        let sub = cx.subscribe_in(&path_input, window, |this: &mut GraphEditor, input, _: &Submit, window, cx| {
            let raw = input.read(cx).text().trim().to_string();
            let target = (!raw.is_empty()).then_some(raw);
            if let Some(focus) = this.remote_folder_picker.as_ref().map(|p| p.focus.clone()) {
                window.focus(&focus, cx);
            }
            this.load_remote_folder(target, cx);
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.remote_folder_picker = Some(RemoteFolderPicker {
            machine,
            purpose,
            current_path: initial.clone().unwrap_or_default(),
            listing: None,
            loading: false,
            error: None,
            missing: false,
            new_folder: None,
            creating: false,
            show_hidden: false,
            path_input,
            selected: 0,
            request_gen: 0,
            focus,
            scroll: ScrollHandle::new(),
            _sub: sub,
        });
        self.load_remote_folder(initial, cx);
    }

    pub(super) fn close_remote_folder_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.remote_folder_picker = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn picker_backend(&self) -> Option<Backend> {
        self.machine(&self.remote_folder_picker.as_ref()?.machine)?.backend.clone()
    }

    fn load_remote_folder(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        let Some(backend) = self.picker_backend() else {
            if let Some(picker) = self.remote_folder_picker.as_mut() {
                picker.loading = false;
                picker.error = Some("원격 백엔드에 연결되어 있지 않아요.".to_string());
            }
            cx.notify();
            return;
        };
        let Some(picker) = self.remote_folder_picker.as_mut() else { return };
        picker.request_gen = picker.request_gen.wrapping_add(1);
        let request_gen = picker.request_gen;
        let include_hidden = picker.show_hidden;
        picker.loading = true;
        picker.error = None;
        picker.missing = false;
        picker.new_folder = None;
        picker.selected = 0;
        if let Some(ref next_path) = path {
            picker.current_path = next_path.clone();
        }
        cx.notify();

        cx.spawn(async move |this, cx| {
            let got =
                cx.background_executor().spawn(async move { backend.list_dir(path.as_deref(), include_hidden) }).await;
            this.update(cx, |this, cx| {
                let Some(picker) = this.remote_folder_picker.as_mut().filter(|p| p.request_gen == request_gen) else {
                    return;
                };
                picker.loading = false;
                match got {
                    Ok(listing) => {
                        let resolved = listing.path.clone();
                        picker.current_path = resolved.clone();
                        let input = picker.path_input.clone();
                        picker.listing = Some(listing);
                        picker.error = None;
                        picker.selected = 0;
                        input.update(cx, |t, cx| t.set_text(resolved, cx));
                    }
                    Err(error) => {
                        picker.missing = error.downcast_ref::<RemoteApiError>().is_some_and(|e| e.status == 404);
                        picker.error = Some(crate::remote::plain_error(&error));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens the inline "new folder" row under the path bar and focuses its name field.
    fn start_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.remote_folder_picker.as_ref() else { return };
        if picker.loading || picker.listing.is_none() || picker.creating {
            return;
        }
        let input = cx.new(|cx| TextInput::new(cx, "", "새 폴더 이름 입력 후 Enter…"));
        let sub = cx.subscribe_in(&input, window, |this: &mut GraphEditor, _, _: &Submit, _, cx| {
            this.submit_new_folder(cx);
        });
        window.focus(&input.focus_handle(cx), cx);
        if let Some(picker) = self.remote_folder_picker.as_mut() {
            picker.new_folder = Some(NewFolderDraft { input, error: None, _sub: sub });
        }
        cx.notify();
    }

    fn cancel_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(picker) = self.remote_folder_picker.as_mut() {
            picker.new_folder = None;
            window.focus(&picker.focus.clone(), cx);
        }
        cx.notify();
    }

    /// Creates the typed folder inside the listed directory, then opens it.
    fn submit_new_folder(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = self.remote_folder_picker.as_mut() else { return };
        let Some(parent) = picker.listing.as_ref().map(|l| l.path.clone()) else { return };
        let Some(draft) = picker.new_folder.as_mut() else { return };
        if picker.creating {
            return;
        }
        let name = draft.input.read(cx).text().trim().to_string();
        if let Some(msg) = new_folder_name_error(&name) {
            draft.error = Some(msg.to_string());
            cx.notify();
            return;
        }
        draft.error = None;
        self.create_remote_folder(move |backend| backend.make_dir(&parent, &name), cx);
    }

    /// Creates the missing path the user typed (with its parents), then opens it.
    fn create_missing_path(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = self.remote_folder_picker.as_ref() else { return };
        let path = picker.current_path.trim().to_string();
        if path.is_empty() || picker.creating {
            return;
        }
        self.create_remote_folder(move |backend| backend.make_dir_all(&path), cx);
    }

    fn create_remote_folder(
        &mut self,
        make: impl FnOnce(&Backend) -> anyhow::Result<String> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.picker_backend() else { return };
        let Some(picker) = self.remote_folder_picker.as_mut() else { return };
        picker.creating = true;
        let request_gen = picker.request_gen;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let got = cx.background_executor().spawn(async move { make(&backend) }).await;
            this.update(cx, |this, cx| {
                // A navigation since the click owns the picker now; drop the stale answer.
                let Some(picker) = this.remote_folder_picker.as_mut().filter(|p| p.request_gen == request_gen) else {
                    return;
                };
                picker.creating = false;
                match got {
                    Ok(path) => this.load_remote_folder(Some(path), cx),
                    Err(error) => {
                        let message = match error.downcast_ref::<RemoteApiError>() {
                            // Backends older than `/api/fs/mkdir` answer the router's bare 404.
                            Some(e) if e.status == 404 && e.message == "not found" => {
                                "원격 데몬이 폴더 만들기를 아직 지원하지 않아요. 원격 데몬을 업데이트해 주세요."
                                    .to_string()
                            }
                            Some(e) => format!("폴더를 만들지 못했어요: {}", e.message),
                            None => format!("폴더를 만들지 못했어요: {}", crate::remote::plain_error(&error)),
                        };
                        match picker.new_folder.as_mut() {
                            Some(draft) => draft.error = Some(message),
                            None => picker.error = Some(message),
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn confirm_remote_folder_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.remote_folder_picker.as_ref() else { return };
        if picker.loading || picker.error.is_some() || picker.listing.is_none() {
            return;
        }
        let path = picker.listing.as_ref().map(|l| l.path.clone()).filter(|p| !p.trim().is_empty()).unwrap_or_default();
        if path.is_empty() {
            return;
        }
        let (machine, purpose) = (picker.machine.clone(), picker.purpose);
        self.close_remote_folder_picker(window, cx);
        self.apply_picked_folder(machine, purpose, path, cx);
    }

    fn remote_folder_picker_key_down(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = e.keystroke.key.as_str();
        if key == "escape" {
            if self.remote_folder_picker.as_ref().is_some_and(|p| p.new_folder.is_some()) {
                self.cancel_new_folder(window, cx);
            } else {
                self.close_remote_folder_picker(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        let input_focused = self.remote_folder_picker.as_ref().is_some_and(|p| {
            p.path_input.focus_handle(cx).is_focused(window)
                || p.new_folder.as_ref().is_some_and(|d| d.input.focus_handle(cx).is_focused(window))
        });
        if input_focused {
            return;
        }
        let Some(picker) = self.remote_folder_picker.as_ref() else { return };
        let show_hidden = picker.show_hidden;
        let visible_paths: Vec<String> = picker
            .listing
            .as_ref()
            .map(|l| visible_dirs(&l.dirs, show_hidden).into_iter().map(|d| d.path.clone()).collect())
            .unwrap_or_default();
        let parent = picker.listing.as_ref().and_then(|l| l.parent.clone());
        let selected = clamp_selection(picker.selected, visible_paths.len());

        match key {
            "up" => {
                if let Some(picker) = self.remote_folder_picker.as_mut() {
                    picker.selected = step_selection(picker.selected, -1, visible_paths.len());
                    picker.scroll.scroll_to_item(picker.selected);
                }
                cx.notify();
                cx.stop_propagation();
            }
            "down" => {
                if let Some(picker) = self.remote_folder_picker.as_mut() {
                    picker.selected = step_selection(picker.selected, 1, visible_paths.len());
                    picker.scroll.scroll_to_item(picker.selected);
                }
                cx.notify();
                cx.stop_propagation();
            }
            "enter" => {
                if let Some(next_path) = visible_paths.get(selected).cloned() {
                    self.load_remote_folder(Some(next_path), cx);
                    cx.stop_propagation();
                }
            }
            "backspace" => {
                if let Some(parent_path) = parent {
                    self.load_remote_folder(Some(parent_path), cx);
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    /// Fullscreen translucent backdrop + centered remote directory picker modal (~520×480).
    pub(super) fn render_remote_folder_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.remote_folder_picker.as_ref()?;
        let machine_label =
            self.machine(&picker.machine).map(|m| m.label().to_string()).unwrap_or_else(|| "원격".to_string());
        let parent = picker.listing.as_ref().and_then(|l| l.parent.clone());
        let dirs: Vec<DirEntry> = picker
            .listing
            .as_ref()
            .map(|l| visible_dirs(&l.dirs, picker.show_hidden).into_iter().cloned().collect())
            .unwrap_or_default();
        let selected = clamp_selection(picker.selected, dirs.len());
        let effective_path = picker
            .listing
            .as_ref()
            .map(|l| l.path.clone())
            .filter(|p| !p.trim().is_empty())
            .unwrap_or_else(|| picker.current_path.trim().to_string());
        let can_confirm =
            !effective_path.is_empty() && !picker.loading && picker.error.is_none() && picker.listing.is_some();
        let retry_path = (!picker.current_path.trim().is_empty()).then(|| picker.current_path.trim().to_string());
        let show_hidden = picker.show_hidden;
        let creating = picker.creating;
        let can_create = !picker.loading && picker.listing.is_some() && picker.error.is_none() && !creating;
        let offer_create_missing = picker.missing && retry_path.is_some() && !creating;

        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(TEXT))
                    .child(purpose_title(picker.purpose)),
            )
            .child(
                div()
                    .flex_none()
                    .px_1p5()
                    .py(px(1.))
                    .rounded_sm()
                    .bg(alpha(BLUE, 0x22))
                    .border_1()
                    .border_color(alpha(BLUE, 0x55))
                    .text_size(px(10.5))
                    .text_color(rgb(BLUE))
                    .child(machine_label),
            )
            .child(div().flex_1())
            .child(ghost("remote-fs-close").px_2().child("×").on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    this.close_remote_folder_picker(window, cx);
                },
            )));

        let path_bar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1p5()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child({
                div()
                    .id("remote-fs-up")
                    .flex_none()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(if parent.is_some() { rgb(MUTED) } else { rgb(FAINT) })
                    .when(parent.is_none(), |d| d.opacity(0.45))
                    .when_some(parent, |d, parent_path| {
                        d.cursor_pointer().hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT))).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.load_remote_folder(Some(parent_path.clone()), cx);
                            },
                        ))
                    })
                    .child("↑ 상위")
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .bg(rgb(BG))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .font_family(MONO)
                    .text_color(rgb(TEXT))
                    .child(picker.path_input.clone()),
            )
            .child(
                div()
                    .id("remote-fs-go")
                    .flex_none()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .child("이동")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let target = this.remote_folder_picker.as_ref().and_then(|p| {
                            let text = p.path_input.read(cx).text().trim().to_string();
                            (!text.is_empty()).then_some(text)
                        });
                        if let Some(focus) = this.remote_folder_picker.as_ref().map(|p| p.focus.clone()) {
                            window.focus(&focus, cx);
                        }
                        this.load_remote_folder(target, cx);
                    })),
            )
            .child(
                div()
                    .id("remote-fs-hidden")
                    .flex_none()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(if show_hidden { alpha(ACCENT, 0x80) } else { rgb(BORDER) })
                    .when(show_hidden, |d| d.bg(alpha(ACCENT, 0x1c)))
                    .text_xs()
                    .text_color(if show_hidden { rgb(ACCENT) } else { rgb(MUTED) })
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .child("숨김 폴더")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        let target = if let Some(p) = this.remote_folder_picker.as_mut() {
                            p.show_hidden = !p.show_hidden;
                            p.selected = 0;
                            let current = p.current_path.trim().to_string();
                            (!current.is_empty()).then_some(current)
                        } else {
                            return;
                        };
                        this.load_remote_folder(target, cx);
                    })),
            )
            .child(
                div()
                    .id("remote-fs-mkdir")
                    .flex_none()
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(if can_create { rgb(MUTED) } else { rgb(FAINT) })
                    .when(!can_create, |d| d.opacity(0.45))
                    .when(can_create, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.start_new_folder(window, cx)))
                    })
                    .child("＋ 새 폴더"),
            );

        let new_folder_row = picker.new_folder.as_ref().map(|draft| {
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(rgb(BORDER))
                .bg(rgb(SURFACE))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(div().flex_none().text_xs().text_color(rgb(FAINT)).child("📁"))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(rgb(BG))
                                .border_1()
                                .border_color(alpha(ACCENT, 0x80))
                                .text_xs()
                                .text_color(rgb(TEXT))
                                .child(draft.input.clone()),
                        )
                        .child(
                            div()
                                .id("remote-fs-mkdir-ok")
                                .flex_none()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .border_color(alpha(ACCENT, 0x88))
                                .bg(alpha(ACCENT, 0x24))
                                .text_xs()
                                .text_color(rgb(ACCENT))
                                .when(creating, |d| d.opacity(0.45))
                                .when(!creating, |d| {
                                    d.cursor_pointer()
                                        .hover(|s| s.bg(alpha(ACCENT, 0x38)))
                                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit_new_folder(cx)))
                                })
                                .child(if creating { "만드는 중…" } else { "만들기" }),
                        )
                        .child(
                            div()
                                .id("remote-fs-mkdir-cancel")
                                .flex_none()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(BORDER))
                                .text_xs()
                                .text_color(rgb(MUTED))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                                .child("취소")
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.cancel_new_folder(window, cx);
                                })),
                        ),
                )
                .when_some(draft.error.clone(), |d, error| {
                    d.child(div().text_xs().line_height(relative(1.4)).text_color(rgb(RED)).child(error))
                })
        });

        let body_content: AnyElement = if picker.loading {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(MUTED))
                .child("원격 폴더 목록을 불러오는 중…")
                .into_any_element()
        } else if let Some(error) = picker.error.clone() {
            div()
                .flex_1()
                .p_4()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .line_height(relative(1.45))
                        .text_color(rgb(RED))
                        .child(format!("폴더를 읽지 못했어요: {error}")),
                )
                .child(
                    div()
                        .id("remote-fs-retry")
                        .px_2p5()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(BORDER_STRONG))
                        .text_xs()
                        .text_color(rgb(TEXT))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(RAISED)))
                        .child("↻ 다시 시도")
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.load_remote_folder(retry_path.clone(), cx);
                        })),
                )
                .when(offer_create_missing, |d| {
                    d.child(
                        div()
                            .id("remote-fs-create-missing")
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(alpha(ACCENT, 0x88))
                            .bg(alpha(ACCENT, 0x24))
                            .text_xs()
                            .text_color(rgb(ACCENT))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(ACCENT, 0x38)))
                            .child("＋ 이 경로에 폴더 만들기")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.create_missing_path(cx))),
                    )
                })
                .when(creating, |d| d.child(div().text_xs().text_color(rgb(MUTED)).child("폴더를 만드는 중…")))
                .into_any_element()
        } else if dirs.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(FAINT))
                .child("하위 폴더가 없어요. 아래 '이 폴더 사용'을 누르면 현재 폴더를 선택해요.")
                .into_any_element()
        } else {
            let rows = dirs.into_iter().enumerate().map(|(i, entry)| {
                let is_selected = i == selected;
                let entry_path = entry.path.clone();
                let entry_name = entry.name.clone();
                let has_ai_graph = entry.has_ai_graph;
                div()
                    .id(("remote-fs-row", i))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .cursor_pointer()
                    .when(is_selected, |d| d.bg(rgb(RAISED)))
                    .when(!is_selected, |d| d.hover(|s| s.bg(alpha(RAISED, 0x80))))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if let Some(p) = this.remote_folder_picker.as_mut() {
                                p.selected = i;
                                let focus = p.focus.clone();
                                window.focus(&focus, cx);
                            }
                            if e.click_count >= 2 {
                                this.load_remote_folder(Some(entry_path.clone()), cx);
                            } else {
                                cx.notify();
                            }
                        }),
                    )
                    .child(div().flex_none().text_xs().text_color(rgb(FAINT)).child("📁"))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .one_line()
                            .text_sm()
                            .font_weight(if is_selected { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(rgb(TEXT))
                            .child(entry_name),
                    )
                    .when(has_ai_graph, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(alpha(ACCENT, 0x22))
                                .text_size(px(10.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(ACCENT))
                                .child(dot(ACCENT, 5.))
                                .child("Wovi"),
                        )
                    })
            });
            div()
                .id("remote-fs-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&picker.scroll)
                .py_1()
                .children(rows)
                .into_any_element()
        };

        let footer = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .px_4()
            .py_2p5()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(SURFACE))
            .child(div().flex_1().min_w_0().one_line().text_xs().font_family(MONO).text_color(rgb(MUTED)).child(
                if effective_path.is_empty() {
                    "선택: (없음)".to_string()
                } else {
                    format!("선택: {effective_path}")
                },
            ))
            .child(
                div()
                    .id("remote-fs-cancel")
                    .flex_none()
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(BORDER))
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISED)).text_color(rgb(TEXT)))
                    .child("취소")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.close_remote_folder_picker(window, cx);
                    })),
            )
            .child(
                div()
                    .id("remote-fs-confirm")
                    .flex_none()
                    .px_3()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .border_color(alpha(ACCENT, 0x88))
                    .bg(alpha(ACCENT, 0x24))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(ACCENT))
                    .when(!can_confirm, |d| d.opacity(0.45))
                    .when(can_confirm, |d| {
                        d.cursor_pointer().hover(|s| s.bg(alpha(ACCENT, 0x38))).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.confirm_remote_folder_picker(window, cx);
                            },
                        ))
                    })
                    .child("이 폴더 사용"),
            );

        let card = div()
            .id("remote-fs-card")
            .w(px(520.))
            .max_w_full()
            .h(px(480.))
            .max_h_full()
            .flex()
            .flex_col()
            .rounded_xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(BORDER_STRONG))
            .shadow_md()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(path_bar)
            .children(new_folder_row)
            .child(div().flex_1().min_h_0().flex().flex_col().child(body_content))
            .child(footer);

        Some(
            div()
                .id("remote-fs-backdrop")
                .absolute()
                // The wheel must not move the canvas behind.
                .occlude()
                .size_full()
                .top_0()
                .left_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(alpha(BG, 0xb0))
                .track_focus(&picker.focus)
                .on_key_down(cx.listener(Self::remote_folder_picker_key_down))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.close_remote_folder_picker(window, cx)),
                )
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, has_ai_graph: bool) -> DirEntry {
        DirEntry { name: name.into(), path: format!("/srv/{name}"), has_ai_graph }
    }

    #[test]
    fn visible_dirs_filters_dot_directories_unless_hidden_enabled() {
        let dirs = vec![entry(".git", false), entry(".ai-graph", false), entry("app", true), entry("docs", false)];
        let shown: Vec<&str> = visible_dirs(&dirs, false).into_iter().map(|d| d.name.as_str()).collect();
        assert_eq!(shown, vec!["app", "docs"]);
        let all: Vec<&str> = visible_dirs(&dirs, true).into_iter().map(|d| d.name.as_str()).collect();
        assert_eq!(all, vec![".git", ".ai-graph", "app", "docs"]);
    }

    #[test]
    fn selection_stepping_and_clamping_handle_empty_and_bounds() {
        assert_eq!(clamp_selection(5, 0), 0);
        assert_eq!(clamp_selection(5, 3), 2);
        assert_eq!(step_selection(0, -1, 0), 0);
        assert_eq!(step_selection(0, -1, 3), 0);
        assert_eq!(step_selection(0, 1, 3), 1);
        assert_eq!(step_selection(2, 1, 3), 2);
        assert_eq!(step_selection(2, -1, 3), 1);
    }

    #[test]
    fn new_folder_names_are_single_components() {
        assert!(new_folder_name_error("").is_some());
        assert!(new_folder_name_error(".").is_some());
        assert!(new_folder_name_error("..").is_some());
        assert!(new_folder_name_error("a/b").is_some());
        assert!(new_folder_name_error("a\\b").is_some());
        assert_eq!(new_folder_name_error("새 프로젝트"), None);
        assert_eq!(new_folder_name_error(".config"), None);
    }

    #[test]
    fn start_path_uses_home_for_add_workspace_and_current_workspace_otherwise() {
        assert_eq!(start_path_for(FolderPurpose::AddWorkspace, "/srv/app"), None);
        assert_eq!(start_path_for(FolderPurpose::GraphWorkspace, " /srv/app "), Some("/srv/app".into()));
        assert_eq!(start_path_for(FolderPurpose::NodeWorkdir(1), "   "), None);
    }
}
