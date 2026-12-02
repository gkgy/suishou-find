use std::{sync::mpsc::Receiver, time::Instant};

use eframe::egui::{self, RichText};

use crate::{
    asset_hub::{self, Client, Error, Mode, Search},
    design,
    i18n::{localized_format, tr},
};

#[derive(Default)]
pub struct AssetBrowser {
    pub mode: Option<Mode>,
    search: Search,
    client: Client,
    selected: Option<usize>,
    reset_scroll: bool,
    scan: Option<Receiver<Result<(), Error>>>,
    scan_feedback: Option<Result<(), Error>>,
}

impl AssetBrowser {
    pub fn mode_buttons(&mut self, ui: &mut egui::Ui, query: &str) -> bool {
        let previous = self.mode;
        for (mode, label) in [
            (None, "找文件名"),
            (Some(Mode::Fast), "搜正文"),
            (Some(Mode::Hybrid), "问AI"),
        ] {
            ui.selectable_value(&mut self.mode, mode, tr(label));
        }
        if previous != self.mode {
            self.search.set_input(self.mode, query, Instant::now());
            self.selected = None;
            self.reset_scroll = true;
        }
        previous != self.mode
    }

    pub fn toolbar(
        &mut self,
        ui: &mut egui::Ui,
        mode: Mode,
        query: &mut String,
        focus: &mut bool,
        allow_keys: bool,
    ) -> bool {
        let query_id = ui.make_persistent_id("asset_query");
        let enter = allow_keys
            && ui.memory(|memory| memory.has_focus(query_id))
            && ui.input(|i| i.modifiers.is_none() && i.key_pressed(egui::Key::Enter));
        let mut submit = false;
        ui.horizontal(|ui| {
            let hybrid = mode == Mode::Hybrid;
            let button_width = if hybrid {
                90.0 + ui.spacing().item_spacing.x
            } else {
                0.0
            };
            let response = ui.add_sized(
                [ui.available_width() - button_width, 40.0],
                egui::TextEdit::singleline(query)
                    .id(query_id)
                    .vertical_align(egui::Align::Center)
                    .hint_text(tr(if hybrid {
                        "输入问题，按回车提问"
                    } else {
                        "搜索资产库中的文件正文"
                    }))
                    .font(egui::FontId::proportional(16.0)),
            );
            if allow_keys
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                if query.is_empty() {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Visible(false));
                } else {
                    query.clear();
                    response.request_focus();
                    self.selected = None;
                }
            }
            if std::mem::take(focus) {
                response.request_focus();
            }
            let now = Instant::now();
            self.search.set_input(self.mode, query, now);
            if response.changed() {
                self.selected = None;
            }
            if hybrid {
                let ask = ui.add_enabled(
                    !query.trim().is_empty() && !self.search.loading(),
                    crate::primary_button(tr("提问")).min_size(egui::vec2(90.0, 40.0)),
                );
                submit = ask.clicked() || enter;
                if submit {
                    ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
                    self.search.submit(now);
                    self.selected = None;
                }
            }
        });
        self.search.tick(&self.client, ui.ctx(), Instant::now());
        submit
    }

    pub fn results(
        &mut self,
        ui: &mut egui::Ui,
        mode: Mode,
        allow_keys: bool,
    ) -> Option<FileAction> {
        let Some(result) = &self.search.result else {
            self.reset_scroll = true;
            if self.search.loading() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tr(if mode == Mode::Hybrid {
                        "正在生成回答…"
                    } else {
                        "正在搜索正文…"
                    }));
                });
            }
            return None;
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                ui.colored_label(egui::Color32::DARK_RED, error_message(error));
                if ui.button(tr("重试")).clicked() {
                    self.search.submit(Instant::now());
                    ui.ctx().request_repaint();
                }
                return None;
            }
        };
        let reset_scroll = std::mem::take(&mut self.reset_scroll);
        let ai = mode == Mode::Hybrid;
        if ai {
            let max_height = (ui.available_height() * 0.45).clamp(64.0, 300.0);
            egui::Frame::new()
                .fill(design::SURFACE)
                .corner_radius(6)
                .inner_margin(12)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.label(design::semibold(tr("AI 综合解答"), design::BODY));
                    let mut scroll = egui::ScrollArea::vertical()
                        .id_salt("asset_answer")
                        .max_height(max_height)
                        .auto_shrink([false, true]);
                    if reset_scroll {
                        scroll = scroll.vertical_scroll_offset(0.0);
                    }
                    scroll.show(ui, |ui| {
                        ui.label(
                            result
                                .answer
                                .as_deref()
                                .filter(|answer| !answer.trim().is_empty())
                                .unwrap_or_else(|| tr("资产盘活未返回回答")),
                        );
                    });
                });
            ui.add_space(8.0);
            ui.label(design::semibold(tr("引用原文件"), design::BODY));
        }
        if result.files.is_empty() {
            ui.label(tr(if ai {
                "没有引用原文件"
            } else {
                "没有找到符合条件的文件"
            }));
            return None;
        }

        let mut action = None;
        let mut keyboard_selection = false;
        if allow_keys {
            let direction = ui.input_mut(|i| {
                if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown) {
                    1
                } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp) {
                    -1
                } else {
                    0
                }
            });
            if direction != 0 {
                self.selected = Some(self.selected.map_or(0, |row| {
                    row.saturating_add_signed(direction)
                        .min(result.files.len() - 1)
                }));
                if let Some(focused) = ui.memory(|memory| memory.focused()) {
                    ui.memory_mut(|memory| memory.surrender_focus(focused));
                }
                keyboard_selection = true;
            }
            if let Some(row) = self.selected
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
            {
                action = Some(FileAction::Open(result.files[row].abs_path.clone()));
            }
        }

        let width = ui.available_width() - 12.0;
        let name_width = width * if ai { 0.35 } else { 0.25 };
        let path_width = width * if ai { 0.65 } else { 0.30 };
        let height = 34.0;
        let (header, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
        let columns = [
            (0.0, name_width, "名称"),
            (name_width, path_width, "完整路径"),
            (
                name_width + path_width,
                width - name_width - path_width,
                "匹配片段",
            ),
        ];
        for &(x, width, label) in &columns[..if ai { 2 } else { 3 }] {
            cell(
                ui,
                header,
                x,
                width,
                design::medium(tr(label), design::BODY),
            );
        }
        ui.separator();
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("asset_files")
            .auto_shrink([false, false]);
        if reset_scroll {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        scroll.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (row, hit) in result.files.iter().enumerate() {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
                let response = ui.interact(rect, ui.id().with(row), egui::Sense::click());
                if self.selected == Some(row) {
                    ui.painter()
                        .rect_filled(rect, 4.0, egui::Color32::from_rgb(224, 242, 245));
                    if keyboard_selection {
                        response.scroll_to_me(None);
                    }
                } else if response.hovered() {
                    ui.painter().rect_filled(rect, 4.0, design::SURFACE);
                }
                cell(
                    ui,
                    rect,
                    0.0,
                    name_width,
                    RichText::new(hit.display_name()).size(design::BODY),
                );
                cell(
                    ui,
                    rect,
                    name_width,
                    path_width,
                    RichText::new(&hit.abs_path).color(design::SECONDARY),
                );
                if !ai {
                    cell(
                        ui,
                        rect,
                        name_width + path_width,
                        columns[2].1,
                        RichText::new(hit.snippet.as_deref().unwrap_or_default())
                            .color(design::SECONDARY),
                    );
                }
                let response = response.on_hover_ui(|ui| {
                    ui.label(&hit.abs_path);
                    if !ai && let Some(snippet) = &hit.snippet {
                        ui.separator();
                        ui.label(snippet);
                    }
                });
                if response.clicked() || crate::result_pointer_click(ui, rect, false) {
                    self.selected = Some(row);
                    ui.ctx().request_repaint();
                }
                if response.double_clicked() || crate::result_pointer_click(ui, rect, true) {
                    action = Some(FileAction::Open(hit.abs_path.clone()));
                }
                response.context_menu(|ui| {
                    if let Some(item) = file_menu(ui, &hit.abs_path, self.scan.is_none()) {
                        action = Some(item);
                    }
                });
            }
        });
        action
    }

    pub fn scan_pending(&self) -> bool {
        self.scan.is_some()
    }

    pub fn submit_scan(&mut self, context: &egui::Context, path: String) {
        let client = self.client.clone();
        self.scan_feedback = None;
        match asset_hub::background(context, move || client.scan(&path)) {
            Ok(receiver) => self.scan = Some(receiver),
            Err(error) => self.scan_feedback = Some(Err(error)),
        }
    }

    pub fn scan_status(&mut self) -> Option<String> {
        if let Some(result) = self.scan.as_ref().and_then(asset_hub::poll) {
            self.scan = None;
            self.scan_feedback = Some(result);
        }
        if self.scan.is_some() {
            return Some(tr("正在提交资产解析…").into());
        }
        self.scan_feedback.as_ref().map(|result| match result {
            Ok(()) => tr("已送入资产盘活后台解析").into(),
            Err(error) => {
                let message = error_message(error);
                localized_format!(
                    "提交解析失败：{message}",
                    "Could not queue analysis: {message}"
                )
            }
        })
    }
}

fn cell(ui: &mut egui::Ui, row: egui::Rect, x: f32, width: f32, text: RichText) {
    let rect = egui::Rect::from_min_size(
        row.min + egui::vec2(x + 8.0, 0.0),
        egui::vec2(width - 16.0, row.height()),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
        |ui| {
            ui.set_clip_rect(ui.clip_rect().intersect(rect));
            ui.add(
                egui::Label::new(text)
                    .truncate()
                    .sense(egui::Sense::hover()),
            );
        },
    );
}

fn error_message(error: &Error) -> String {
    match error {
        Error::Offline => tr("资产盘活后台未启动（127.0.0.1:8020）").into(),
        Error::Timeout => tr("资产盘活请求超时，请重试").into(),
        Error::InvalidResponse => tr("无法读取资产盘活的响应").into(),
        Error::NoEligibleFiles => tr("没有可加入资产库的文件").into(),
        Error::RequestFailed => tr("资产盘活请求失败，请重试").into(),
        Error::Http(code) => localized_format!(
            "资产盘活请求失败（HTTP {code}）",
            "Asset Hub request failed (HTTP {code})"
        ),
    }
}

pub enum FileAction {
    Open(String),
    Reveal(String),
    Scan(String),
}

pub fn file_menu(ui: &mut egui::Ui, path: &str, scan_enabled: bool) -> Option<FileAction> {
    let action = if ui.button(tr("打开")).clicked() {
        Some(FileAction::Open(path.to_owned()))
    } else if ui.button(tr("在访达中显示")).clicked() {
        Some(FileAction::Reveal(path.to_owned()))
    } else if ui.button(tr("复制完整路径")).clicked() {
        ui.ctx().copy_text(path.to_owned());
        ui.close();
        None
    } else if ui
        .add_enabled(scan_enabled, egui::Button::new(tr("加入资产库深度解析")))
        .clicked()
    {
        Some(FileAction::Scan(path.to_owned()))
    } else {
        None
    };
    if action.is_some() {
        ui.close();
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asset_hub::{Hit, Results};

    #[test]
    fn keyboard_opens_the_selected_content_or_source_file() {
        for mode in [Mode::Fast, Mode::Hybrid] {
            let mut browser = AssetBrowser {
                mode: Some(mode),
                ..AssetBrowser::default()
            };
            browser.search.result = Some(Ok(Results {
                files: ["/first.txt", "/second.txt"]
                    .map(|path| Hit {
                        name: None,
                        abs_path: path.into(),
                        snippet: Some("A matching excerpt".into()),
                    })
                    .into(),
                answer: Some("An answer".into()),
            }));
            let context = egui::Context::default();
            crate::install_chinese_font(&context);
            let mut action = None;
            for key in [egui::Key::ArrowDown, egui::Key::ArrowDown, egui::Key::Enter] {
                let mut output = context.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(720.0, 480.0),
                        )),
                        events: vec![egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        }],
                        ..egui::RawInput::default()
                    },
                    |ui| {
                        if let Some(item) = browser.results(ui, mode, true) {
                            action = Some(item);
                        }
                    },
                );
                output.textures_delta.clear();
            }
            assert!(matches!(action, Some(FileAction::Open(path)) if path == "/second.txt"));
        }
    }
}
