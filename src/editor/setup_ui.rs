//! First-run setup (O1): a machine without any graph shows three steps instead of an example
//! graph — pick the work folder, check the CLIs, then start from a template or a single agent.

use gpui::{AnyElement, ClickEvent, Context, FontWeight, PathPromptOptions, div, prelude::*, px, relative, rgb};

use crate::machines::MachineId;

use super::GraphEditor;
use super::components::{OneLine, card, ghost};
use super::machines_ui::ViewState;
use super::picker_cards::{PickerMode, PickerOpts, Starter};
use super::remote_fs_modal::FolderPurpose;
use super::theme::{ACCENT, BORDER, FAINT, MUTED, TEXT, alpha};
use super::toast::Severity;

impl GraphEditor {
    /// The setup screen shows while the machine on screen has no graph at all.
    pub(super) fn needs_setup(&self) -> bool {
        self.view == ViewState::Empty && self.store_index.graphs.is_empty()
    }

    /// The folder picked on the setup screen, if it was picked on the machine on screen.
    fn setup_folder(&self) -> Option<&str> {
        self.setup_dir.as_ref().filter(|(m, _)| *m == self.active_machine).map(|(_, d)| d.as_str())
    }

    /// Step 1: a folder on the machine on screen (never this process's current folder).
    pub(super) fn pick_setup_folder(&mut self, cx: &mut Context<Self>) {
        if self.active_machine != MachineId::Local {
            self.folder_picker_request = Some((self.active_machine.clone(), FolderPurpose::SetupFolder));
            cx.notify();
            return;
        }
        let rx =
            cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(path) = paths.into_iter().next() else { return };
            this.update(cx, |this, cx| {
                this.setup_dir = Some((MachineId::Local, path.display().to_string()));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A new graph from a starter: in the setup folder while setting up, else next to the graph
    /// on screen.
    pub(super) fn new_graph_from_starter(&mut self, starter: Starter, cx: &mut Context<Self>) {
        let workspace = if self.view == ViewState::Ready {
            self.graph.workspace.clone()
        } else {
            match self.setup_folder() {
                Some(dir) => dir.to_string(),
                None => {
                    self.notice_with(Severity::Warn, "작업 폴더를 선택해 주세요");
                    cx.notify();
                    return;
                }
            }
        };
        self.create_graph_with(self.active_machine.clone(), workspace, starter, cx);
    }

    pub(super) fn render_first_run(&self, label: &str, cx: &mut Context<Self>) -> AnyElement {
        let step = |n: &'static str, title: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .size(px(20.))
                        .flex_none()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(alpha(ACCENT, 0x22))
                        .text_xs()
                        .text_color(rgb(ACCENT))
                        .child(n),
                )
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(rgb(TEXT)).child(title))
        };
        let button = |id: &'static str, text: &'static str| {
            ghost(id).flex_none().text_xs().border_1().border_color(rgb(BORDER)).child(text)
        };
        let folder = self.setup_folder().map(str::to_string);
        let folder_step = card()
            .gap_2()
            .child(step("1", "작업 폴더"))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(MUTED))
                    .line_height(relative(1.45))
                    .child("에이전트가 파일을 읽고 쓰는 폴더예요. 그래프도 이 폴더의 .ai-graph/ 에 함께 저장돼요."),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .one_line()
                            .text_xs()
                            .text_color(rgb(if folder.is_some() { TEXT } else { FAINT }))
                            .child(folder.clone().unwrap_or_else(|| "아직 선택하지 않았어요".to_string())),
                    )
                    .child(
                        button("setup-pick-folder", if folder.is_some() { "바꾸기…" } else { "폴더 선택…" })
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_setup_folder(cx))),
                    ),
            );
        let start_step = card().gap_2().child(step("3", "시작하기")).child(match &folder {
            None => div()
                .text_xs()
                .text_color(rgb(FAINT))
                .child("작업 폴더를 고르면 템플릿이나 에이전트 하나로 시작할 수 있어요.")
                .into_any_element(),
            Some(_) => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(self.render_template_cards(
                    PickerOpts {
                        mode: PickerMode::NewGraph,
                        only_installed: true,
                        show_runtimes: true,
                        id_prefix: "setup",
                    },
                    cx,
                ))
                .child(div().flex().child(button("setup-empty-graph", "빈 그래프로 시작").on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| this.new_graph_from_starter(Starter::Empty, cx)),
                )))
                .into_any_element(),
        });
        div()
            .id("first-run")
            .w(px(720.))
            .max_w_full()
            .max_h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(TEXT))
                            .child(format!("{label}에서 시작하기")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(MUTED))
                            .child("폴더를 고르고, 쓸 CLI를 확인한 뒤, 첫 그래프를 만들어요."),
                    ),
            )
            .child(folder_step)
            .child(div().flex().flex_col().gap_1().child(step("2", "CLI 확인")).child(self.render_health_card(cx)))
            .child(start_step)
            .into_any_element()
    }
}
