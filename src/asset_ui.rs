use std::{
    collections::VecDeque,
    path::Path,
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};

use crate::{
    asset_hub::{self, Client, Error, Health, Mode, Search, compact_snippet},
    design,
    i18n::{localized_format, tr},
    markdown,
};

const HISTORY_LIMIT: usize = 10;
const COPY_FEEDBACK_DURATION: Duration = Duration::from_secs(2);
const HEALTH_REFRESH_INTERVAL: Duration = Duration::from_secs(15);
const SCAN_POLL_INTERVAL: Duration = Duration::from_secs(2);
const SCAN_POLL_TIMEOUT: Duration = Duration::from_secs(180);
const SCAN_POLL_MAX_ERRORS: u8 = 3;

enum ScanState {
    Idle,
    Submitting {
        name: String,
        receiver: Receiver<Result<usize, Error>>,
    },
    Polling {
        name: String,
        queued: usize,
        started_at: Instant,
        next_poll_at: Instant,
        in_flight: Option<Receiver<Result<Health, Error>>>,
        consecutive_errors: u8,
    },
    Finished(String),
}

impl Default for ScanState {
    fn default() -> Self {
        Self::Idle
    }
}

#[derive(Default)]
pub struct AssetBrowser {
    pub mode: Option<Mode>,
    pub fast_query: String,
    pub hybrid_query: String,
    search: Search,
    client: Client,
    selected: Option<usize>,
    reset_scroll: bool,
    copied_at: Option<Instant>,
    question_history: VecDeque<String>,
    health: Option<Result<Health, Error>>,
    health_receiver: Option<Receiver<Result<Health, Error>>>,
    health_checked_at: Option<Instant>,
    scan_state: ScanState,
}

impl AssetBrowser {
    pub fn switch_mode(&mut self, target: Option<Mode>, context: &egui::Context) -> bool {
        if self.mode == target {
            return false;
        }
        self.mode = target;
        let now = Instant::now();
        let draft = match target {
            None => "",
            Some(Mode::Fast) => self.fast_query.as_str(),
            Some(Mode::Hybrid) => self.hybrid_query.as_str(),
        };
        self.search.set_input(target, draft, now);
        self.selected = None;
        self.reset_scroll = true;
        if target.is_some() {
            self.maybe_refresh_health(context, now, false);
        }
        true
    }

    pub fn ask_about_file(&mut self, context: &egui::Context, path: &str) {
        let name = file_display_name(path);
        self.hybrid_query = localized_format!(
            "请总结并说明文件「{name}」（{path}）的核心内容",
            "Summarize the key points of \"{name}\" ({path})"
        );
        self.mode = Some(Mode::Hybrid);
        let now = Instant::now();
        self.search
            .set_input(Some(Mode::Hybrid), &self.hybrid_query, now);
        self.selected = None;
        self.reset_scroll = true;
        self.maybe_refresh_health(context, now, false);
    }

    pub fn mode_buttons(&mut self, ui: &mut egui::Ui) -> bool {
        let mut target = self.mode;
        for (mode, label, shortcut) in [
            (None, "找文件名", "⌘1"),
            (Some(Mode::Fast), "搜正文", "⌘2"),
            (Some(Mode::Hybrid), "问AI", "⌘3"),
        ] {
            ui.selectable_value(&mut target, mode, tr(label))
                .on_hover_text(shortcut);
        }
        let changed = self.switch_mode(target, ui.ctx());
        if self.mode.is_some() {
            let now = Instant::now();
            self.poll_health(ui.ctx(), now);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.health_badge(ui, now);
            });
        }
        changed
    }

    fn maybe_refresh_health(&mut self, context: &egui::Context, now: Instant, force: bool) {
        if self.health_receiver.is_some() {
            return;
        }
        let stale = force
            || self
                .health_checked_at
                .is_none_or(|checked| now.saturating_duration_since(checked) >= HEALTH_REFRESH_INTERVAL);
        if !stale {
            return;
        }
        let client = self.client.clone();
        match asset_hub::background(context, move || client.health()) {
            Ok(receiver) => self.health_receiver = Some(receiver),
            Err(error) => {
                self.health = Some(Err(error));
                self.health_checked_at = Some(now);
            }
        }
    }

    fn poll_health(&mut self, context: &egui::Context, now: Instant) {
        if let Some(result) = self.health_receiver.as_ref().and_then(asset_hub::poll) {
            self.health_receiver = None;
            self.health = Some(result);
            self.health_checked_at = Some(now);
        }
        self.maybe_refresh_health(context, now, false);
        if self.health_receiver.is_none()
            && let Some(checked) = self.health_checked_at
        {
            let elapsed = now.saturating_duration_since(checked);
            if elapsed < HEALTH_REFRESH_INTERVAL {
                context.request_repaint_after(HEALTH_REFRESH_INTERVAL - elapsed);
            }
        }
    }

    fn health_badge(&mut self, ui: &mut egui::Ui, now: Instant) {
        let (dot_color, text, tooltip) = match &self.health {
            None => (
                design::SECONDARY,
                tr("正在检测资产库…").to_owned(),
                tr("正在连接本机资产库（127.0.0.1:8020）").to_owned(),
            ),
            Some(Err(error)) => (
                Color32::from_rgb(185, 28, 28),
                tr("资产库未连接").to_owned(),
                format!(
                    "{}\n{}",
                    error_message(error, None),
                    tr("点击重新检测")
                ),
            ),
            Some(Ok(health)) => {
                let mut parts = vec![localized_format!(
                    "资产库在线 · {} 份",
                    "Asset Hub · {} assets",
                    health.assets
                )];
                let dot = if health.ai_disconnected() {
                    parts.push(tr("AI 未连接").to_owned());
                    Color32::from_rgb(217, 119, 6)
                } else if health.ai_busy() {
                    parts.push(tr("AI 算力忙碌").to_owned());
                    Color32::from_rgb(217, 119, 6)
                } else if health.scan_busy() {
                    parts.push(tr("解析中").to_owned());
                    Color32::from_rgb(217, 119, 6)
                } else if health.background_scanning() {
                    parts.push(tr("后台补扫中").to_owned());
                    Color32::from_rgb(14, 116, 144)
                } else {
                    Color32::from_rgb(22, 163, 74)
                };
                let mut detail = localized_format!(
                    "已收录资产：{} 份\n待解析队列：{} · 正在处理：{}",
                    "Indexed assets: {}\nQueued: {} · Active: {}",
                    health.assets,
                    health.queued,
                    health.active
                );
                if let Some(tarmac) = &health.tarmac {
                    let ai_state = if !tarmac.connected {
                        tr("未连接")
                    } else if tarmac.yielding {
                        tr("算力让行/忙碌")
                    } else {
                        tr("就绪")
                    };
                    detail.push('\n');
                    detail.push_str(&localized_format!(
                        "本地 AI：{}（活跃请求 {}）",
                        "Local AI: {} (active requests: {})",
                        ai_state,
                        tarmac.active_requests
                    ));
                }
                if let Some(idle) = &health.idle_scan
                    && idle.enabled
                {
                    detail.push('\n');
                    detail.push_str(&localized_format!(
                        "后台补扫：{}（待补扫估算 {}）",
                        "Background scan: {} (pending ~{})",
                        if idle.running {
                            tr("运行中")
                        } else {
                            tr("空闲")
                        },
                        idle.pending_estimate
                    ));
                }
                detail.push('\n');
                detail.push_str(tr("点击刷新状态"));
                (dot, parts.join(" · "), detail)
            }
        };

        let response = egui::Frame::new()
            .fill(Color32::WHITE)
            .corner_radius(CornerRadius::same(12))
            .stroke(Stroke::new(1.0, design::BORDER))
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (dot_rect, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
                    ui.painter()
                        .circle_filled(dot_rect.center(), 4.0, dot_color);
                    ui.label(
                        RichText::new(text)
                            .size(design::CAPTION)
                            .color(design::SECONDARY),
                    );
                });
            })
            .response
            .interact(egui::Sense::click())
            .on_hover_text(tooltip);

        if response.clicked() {
            self.maybe_refresh_health(ui.ctx(), now, true);
        }
    }

    pub fn toolbar(
        &mut self,
        ui: &mut egui::Ui,
        mode: Mode,
        focus: &mut bool,
        allow_keys: bool,
    ) -> bool {
        let query_id = query_input_id(mode);
        let enter = allow_keys
            && ui.memory(|memory| memory.has_focus(query_id))
            && ui.input(|i| i.modifiers.is_none() && i.key_pressed(egui::Key::Enter));
        let mut submit = false;
        let now = Instant::now();
        let loading = self.search.loading(mode);
        let mut history_pick: Option<String> = None;

        ui.horizontal(|ui| {
            let hybrid = mode == Mode::Hybrid;
            let button_width = if hybrid {
                96.0 + ui.spacing().item_spacing.x
            } else {
                0.0
            };
            let query = match mode {
                Mode::Fast => &mut self.fast_query,
                Mode::Hybrid => &mut self.hybrid_query,
            };
            let response = ui.add_sized(
                [ui.available_width() - button_width, 40.0],
                egui::TextEdit::singleline(query)
                    .id(query_id)
                    .vertical_align(egui::Align::Center)
                    .hint_text(tr(if hybrid {
                        "输入问题，按回车提问"
                    } else {
                        "搜索资产库中的文件正文（按回车立即刷新）"
                    }))
                    .font(egui::FontId::proportional(16.0)),
            );
            if allow_keys
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                if loading {
                    self.search.cancel(mode);
                    response.request_focus();
                } else if query.is_empty() {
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
            let current_query = query.clone();
            self.search.set_input(Some(mode), &current_query, now);
            if response.changed() && !hybrid {
                self.selected = None;
            }
            if enter {
                // Always consume Enter when the search input is focused so it can never
                // leak to the results list and accidentally open a previously selected file.
                ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
                if loading || current_query.trim().is_empty() {
                    response.request_focus();
                }
                submit = true;
            }
            if hybrid {
                if loading {
                    if ui
                        .add_sized([96.0, 40.0], egui::Button::new(tr("取消")))
                        .clicked()
                    {
                        self.search.cancel(Mode::Hybrid);
                    }
                } else {
                    let ask = ui.add_enabled(
                        !current_query.trim().is_empty(),
                        crate::primary_button(tr("提问")).min_size(egui::vec2(96.0, 40.0)),
                    );
                    if (ask.clicked() || enter) && !current_query.trim().is_empty() {
                        self.record_history(&current_query);
                        self.search.submit_mode(Mode::Hybrid, now, false);
                        self.selected = None;
                        self.reset_scroll = true;
                        submit = true;
                    }
                }
            } else if enter && !current_query.trim().is_empty() {
                self.search.submit_mode(Mode::Fast, now, true);
                self.selected = None;
                self.reset_scroll = true;
                submit = true;
            }
        });

        if mode == Mode::Hybrid && !self.question_history.is_empty() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(tr("最近提问"))
                        .size(design::CAPTION)
                        .color(design::SECONDARY),
                );
                egui::ScrollArea::horizontal()
                    .id_salt("ai_question_history")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            for item in &self.question_history {
                                let label = truncate_chars(item, 20);
                                let chip = ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(label)
                                                .size(design::CAPTION)
                                                .color(design::TEXT),
                                        )
                                        .fill(Color32::WHITE)
                                        .corner_radius(CornerRadius::same(12)),
                                    )
                                    .on_hover_text(item);
                                if chip.clicked() {
                                    history_pick = Some(item.clone());
                                }
                            }
                        });
                    });
            });
        }

        if let Some(question) = history_pick {
            self.hybrid_query = question.clone();
            self.search.set_input(Some(Mode::Hybrid), &question, now);
            if !self.search.loading(Mode::Hybrid) {
                self.record_history(&question);
                self.search.submit_mode(Mode::Hybrid, now, false);
                self.selected = None;
                self.reset_scroll = true;
                submit = true;
            }
        }

        self.search.tick(&self.client, ui.ctx(), Instant::now());
        submit
    }

    pub fn record_history(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(pos) = self.question_history.iter().position(|item| item == trimmed) {
            self.question_history.remove(pos);
        }
        if self.question_history.len() >= HISTORY_LIMIT {
            self.question_history.pop_back();
        }
        self.question_history.push_front(trimmed.to_owned());
    }

    pub fn results(
        &mut self,
        ui: &mut egui::Ui,
        mode: Mode,
        allow_keys: bool,
    ) -> Option<FileAction> {
        let now = Instant::now();
        let loading = self.search.loading(mode);
        if loading {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
            let secs = self.search.elapsed(mode, now).unwrap_or_default().as_secs();
            let status_text = if mode == Mode::Hybrid {
                localized_format!("正在生成回答… {secs}s", "Generating an answer… {secs}s")
            } else if secs > 0 {
                localized_format!("正在搜索正文… {secs}s", "Searching file contents… {secs}s")
            } else {
                tr("正在搜索正文…").to_owned()
            };
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(status_text);
                if ui.button(tr("取消")).clicked() {
                    self.search.cancel(mode);
                }
            });
            if self.search.result(mode).is_none() {
                self.reset_scroll = true;
                return None;
            }
            ui.add_space(6.0);
        }

        let Some(result) = self.search.result(mode) else {
            self.reset_scroll = true;
            return None;
        };

        let result = match result {
            Ok(result) => result.clone(),
            Err(error) => {
                ui.colored_label(Color32::DARK_RED, error_message(error, Some(mode)));
                if ui.button(tr("重试")).clicked() {
                    self.search.submit_mode(mode, Instant::now(), true);
                    ui.ctx().request_repaint();
                }
                return None;
            }
        };

        let reset_scroll = std::mem::take(&mut self.reset_scroll);
        let ai = mode == Mode::Hybrid;
        let show_snippet = !ai || result.degraded;
        let mut regenerate_ai = false;

        if ai {
            if result.degraded {
                egui::Frame::new()
                    .fill(Color32::from_rgb(255, 248, 231))
                    .corner_radius(CornerRadius::same(6))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(235, 198, 118)))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let label = ui.label(
                                design::medium(
                                    tr("当前本地 AI 算力忙碌，已秒级回退为精确检索"),
                                    design::CAPTION + 0.5,
                                )
                                .color(Color32::from_rgb(138, 86, 0)),
                            );
                            if let Some(status) = &result.graph_status {
                                label.on_hover_text(format!("graph_status: {status}"));
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(
                                            !loading,
                                            egui::Button::new(tr("重新用 AI 生成")),
                                        )
                                        .clicked()
                                    {
                                        regenerate_ai = true;
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(6.0);
            }

            let answer_text = result
                .answer
                .as_deref()
                .filter(|answer| !answer.trim().is_empty());
            let copied_recently = self.copied_at.is_some_and(|at| {
                let elapsed = now.saturating_duration_since(at);
                if elapsed < COPY_FEEDBACK_DURATION {
                    ui.ctx()
                        .request_repaint_after(COPY_FEEDBACK_DURATION - elapsed);
                    true
                } else {
                    false
                }
            });

            let max_height = (ui.available_height() * 0.45).clamp(80.0, 320.0);
            egui::Frame::new()
                .fill(design::SURFACE)
                .corner_radius(6)
                .stroke(Stroke::new(1.0, design::BORDER))
                .inner_margin(12)
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(design::semibold(tr("AI 综合解答"), design::BODY));
                        ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                if let Some(raw) = answer_text {
                                    if ui.button(tr("一键复制")).clicked() {
                                        ui.ctx().copy_text(raw.to_owned());
                                        self.copied_at = Some(Instant::now());
                                    }
                                    if copied_recently {
                                        ui.label(
                                            RichText::new(tr("已复制"))
                                                .size(design::CAPTION)
                                                .color(design::ACCENT_TEXT),
                                        );
                                    }
                                }
                            },
                        );
                    });
                    ui.add_space(4.0);
                    let mut scroll = egui::ScrollArea::vertical()
                        .id_salt("asset_answer")
                        .max_height(max_height)
                        .auto_shrink([false, true]);
                    if reset_scroll {
                        scroll = scroll.vertical_scroll_offset(0.0);
                    }
                    scroll.show(ui, |ui| {
                        if let Some(raw) = answer_text {
                            markdown::render(ui, raw);
                        } else {
                            ui.add(
                                egui::Label::new(tr("资产盘活未返回回答"))
                                    .wrap()
                                    .selectable(true),
                            );
                        }
                    });
                });
            ui.add_space(8.0);
            ui.label(design::semibold(
                tr(if result.degraded {
                    "精确检索命中文件"
                } else {
                    "引用原文件"
                }),
                design::BODY,
            ));
        }

        if regenerate_ai {
            let query = self
                .search
                .result_query(Mode::Hybrid)
                .filter(|q| !q.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| self.hybrid_query.clone());
            if !query.trim().is_empty() {
                self.hybrid_query = query.clone();
                self.search.set_input(Some(Mode::Hybrid), &query, now);
                self.record_history(&query);
                self.search.submit_mode(Mode::Hybrid, now, true);
                self.reset_scroll = true;
                ui.ctx().request_repaint();
            }
        }

        if result.files.is_empty() {
            ui.label(tr(if ai && !result.degraded {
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
            let query_focused = ui.memory(|memory| memory.has_focus(query_input_id(mode)));
            if !query_focused
                && let Some(row) = self.selected
                && row < result.files.len()
                && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
            {
                action = Some(FileAction::Open(result.files[row].abs_path.clone()));
            }
        }

        let width = ui.available_width() - 12.0;
        let name_width = width * if show_snippet { 0.25 } else { 0.35 };
        let path_width = width * if show_snippet { 0.30 } else { 0.65 };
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
        for &(x, col_width, label) in &columns[..if show_snippet { 3 } else { 2 }] {
            cell(
                ui,
                header,
                x,
                col_width,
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
        let scan_enabled = !self.scan_pending();
        scroll.show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (row, hit) in result.files.iter().enumerate() {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
                let response = ui.interact(rect, ui.id().with(row), egui::Sense::click());
                if self.selected == Some(row) {
                    ui.painter()
                        .rect_filled(rect, 4.0, Color32::from_rgb(224, 242, 245));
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
                if show_snippet {
                    let single_line = hit
                        .snippet
                        .as_deref()
                        .map(compact_snippet)
                        .unwrap_or_default();
                    cell(
                        ui,
                        rect,
                        name_width + path_width,
                        columns[2].1,
                        RichText::new(single_line).color(design::SECONDARY),
                    );
                }
                let response = response.on_hover_ui(|ui| {
                    ui.set_max_width(520.0);
                    ui.add(egui::Label::new(&hit.abs_path).wrap());
                    if show_snippet
                        && let Some(snippet) = &hit.snippet
                        && !snippet.trim().is_empty()
                    {
                        ui.separator();
                        ui.add(egui::Label::new(snippet).wrap());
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
                    if let Some(item) = file_menu(ui, &hit.abs_path, scan_enabled) {
                        action = Some(item);
                    }
                });
            }
        });
        action
    }

    pub fn scan_pending(&self) -> bool {
        matches!(self.scan_state, ScanState::Submitting { .. })
    }

    pub fn submit_scan(&mut self, context: &egui::Context, path: String) {
        let name = file_display_name(&path).to_owned();
        let client = self.client.clone();
        match asset_hub::background(context, move || client.scan(&path)) {
            Ok(receiver) => {
                self.scan_state = ScanState::Submitting { name, receiver };
            }
            Err(error) => {
                let message = error_message(&error, None);
                self.scan_state = ScanState::Finished(localized_format!(
                    "提交「{name}」解析失败：{message}",
                    "Could not queue \"{name}\": {message}"
                ));
            }
        }
    }

    pub fn scan_status(&mut self, context: &egui::Context) -> Option<String> {
        let now = Instant::now();
        let mut next_state: Option<ScanState> = None;

        match &mut self.scan_state {
            ScanState::Idle => return None,
            ScanState::Finished(message) => return Some(message.clone()),
            ScanState::Submitting { name, receiver } => {
                if let Some(result) = asset_hub::poll(receiver) {
                    let name = name.clone();
                    match result {
                        Ok(queued) => {
                            next_state = Some(ScanState::Polling {
                                name,
                                queued,
                                started_at: now,
                                next_poll_at: now + SCAN_POLL_INTERVAL,
                                in_flight: None,
                                consecutive_errors: 0,
                            });
                            context.request_repaint_after(SCAN_POLL_INTERVAL);
                        }
                        Err(error) => {
                            let message = error_message(&error, None);
                            next_state = Some(ScanState::Finished(localized_format!(
                                "提交「{name}」解析失败：{message}",
                                "Could not queue \"{name}\": {message}"
                            )));
                        }
                    }
                } else {
                    return Some(localized_format!(
                        "正在提交「{name}」加入资产库解析…",
                        "Queuing \"{name}\" for Asset Hub analysis…"
                    ));
                }
            }
            ScanState::Polling {
                name,
                queued,
                started_at,
                next_poll_at,
                in_flight,
                consecutive_errors,
            } => {
                let display_name = name.clone();
                let queued_count = *queued;
                if let Some(rx) = in_flight.as_ref() {
                    if let Some(result) = asset_hub::poll(rx) {
                        *in_flight = None;
                        match result {
                            Ok(health) => {
                                self.health = Some(Ok(health.clone()));
                                self.health_checked_at = Some(now);
                                if health.queued == 0 && health.active == 0 {
                                    self.search.clear_cache();
                                    next_state = Some(ScanState::Finished(localized_format!(
                                        "「{display_name}」资产解析已完成",
                                        "Asset analysis finished for \"{display_name}\""
                                    )));
                                } else {
                                    *consecutive_errors = 0;
                                    *next_poll_at = now + SCAN_POLL_INTERVAL;
                                    context.request_repaint_after(SCAN_POLL_INTERVAL);
                                }
                            }
                            Err(_) => {
                                *consecutive_errors += 1;
                                if *consecutive_errors >= SCAN_POLL_MAX_ERRORS {
                                    next_state = Some(ScanState::Finished(localized_format!(
                                        "已提交「{display_name}」解析（入队 {queued_count} 项），状态轮询中断",
                                        "Queued \"{display_name}\" ({queued_count} items); status polling stopped"
                                    )));
                                } else {
                                    *next_poll_at = now + SCAN_POLL_INTERVAL;
                                    context.request_repaint_after(SCAN_POLL_INTERVAL);
                                }
                            }
                        }
                    } else if now.saturating_duration_since(*started_at) >= SCAN_POLL_TIMEOUT {
                        *in_flight = None;
                        next_state = Some(ScanState::Finished(localized_format!(
                            "「{display_name}」仍在后台解析中（已入队 {queued_count} 项）",
                            "\"{display_name}\" is still processing in the background ({queued_count} queued)"
                        )));
                    }
                } else if now.saturating_duration_since(*started_at) >= SCAN_POLL_TIMEOUT {
                    next_state = Some(ScanState::Finished(localized_format!(
                        "「{display_name}」仍在后台解析中（已入队 {queued_count} 项）",
                        "\"{display_name}\" is still processing in the background ({queued_count} queued)"
                    )));
                } else if now >= *next_poll_at {
                    *next_poll_at = now + SCAN_POLL_INTERVAL;
                    let client = self.client.clone();
                    match asset_hub::background(context, move || client.health()) {
                        Ok(receiver) => *in_flight = Some(receiver),
                        Err(_) => {
                            *consecutive_errors += 1;
                            if *consecutive_errors >= SCAN_POLL_MAX_ERRORS {
                                next_state = Some(ScanState::Finished(localized_format!(
                                    "已提交「{display_name}」解析（入队 {queued_count} 项），状态轮询中断",
                                    "Queued \"{display_name}\" ({queued_count} items); status polling stopped"
                                )));
                            } else {
                                context.request_repaint_after(SCAN_POLL_INTERVAL);
                            }
                        }
                    }
                } else {
                    context.request_repaint_after(*next_poll_at - now);
                }
            }
        }

        if let Some(state) = next_state {
            self.scan_state = state;
        }

        match &self.scan_state {
            ScanState::Idle => None,
            ScanState::Submitting { name, .. } => Some(localized_format!(
                "正在提交「{name}」加入资产库解析…",
                "Queuing \"{name}\" for Asset Hub analysis…"
            )),
            ScanState::Polling { name, queued, .. } => Some(localized_format!(
                "已提交「{name}」解析（入队 {queued} 项），后台处理中…",
                "Queued \"{name}\" ({queued} items), processing in background…"
            )),
            ScanState::Finished(message) => Some(message.clone()),
        }
    }
}

fn query_input_id(mode: Mode) -> egui::Id {
    egui::Id::new(match mode {
        Mode::Fast => "asset_query_fast",
        Mode::Hybrid => "asset_query_hybrid",
    })
}

fn file_display_name(path: &str) -> &str {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

fn cell(ui: &mut egui::Ui, row: egui::Rect, x: f32, width: f32, text: RichText) {
    let rect = egui::Rect::from_min_size(
        row.min + egui::vec2(x + 8.0, 0.0),
        egui::vec2((width - 16.0).max(0.0), row.height()),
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

pub(crate) fn error_message(error: &Error, mode: Option<Mode>) -> String {
    match error {
        Error::Offline => tr("资产盘活后台未启动（127.0.0.1:8020）").into(),
        Error::Timeout => match mode {
            Some(Mode::Hybrid) => {
                tr("AI 生成回答超时（超过 110 秒），本地算力可能正忙，请稍后重试").into()
            }
            Some(Mode::Fast) => tr("搜正文请求超时（超过 5 秒），请重试").into(),
            None => tr("资产盘活请求超时（超过 5 秒），请重试").into(),
        },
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
    AskAi(String),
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
    } else if ui.button(tr("用 AI 提问此文件")).clicked() {
        Some(FileAction::AskAi(path.to_owned()))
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
            browser.search.set_result_for_test(
                mode,
                Ok(Results {
                    files: ["/first.txt", "/second.txt"]
                        .map(|path| Hit {
                            name: None,
                            abs_path: path.into(),
                            snippet: Some("A matching\nexcerpt".into()),
                        })
                        .into(),
                    answer: Some("An answer".into()),
                    degraded: false,
                    graph_status: None,
                }),
            );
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

    #[test]
    fn timeout_messages_distinguish_fast_and_ai_modes() {
        let fast = error_message(&Error::Timeout, Some(Mode::Fast));
        let hybrid = error_message(&Error::Timeout, Some(Mode::Hybrid));
        assert!(fast.contains('5'));
        assert!(hybrid.contains("110"));
        assert_ne!(fast, hybrid);
    }

    #[test]
    fn history_deduplicates_and_caps_at_limit() {
        let mut browser = AssetBrowser::default();
        for i in 0..12 {
            browser.record_history(&format!("question {i}"));
        }
        assert_eq!(browser.question_history.len(), HISTORY_LIMIT);
        assert_eq!(browser.question_history.front().unwrap(), "question 11");
        browser.record_history("question 5");
        assert_eq!(browser.question_history.len(), HISTORY_LIMIT);
        assert_eq!(browser.question_history.front().unwrap(), "question 5");
    }

    #[test]
    fn ask_about_file_switches_to_hybrid_and_prefills_name_and_path() {
        let context = egui::Context::default();
        let mut browser = AssetBrowser::default();
        browser.ask_about_file(&context, "/Users/demo/docs/report.pdf");
        assert_eq!(browser.mode, Some(Mode::Hybrid));
        assert!(browser.hybrid_query.contains("report.pdf"));
        assert!(browser.hybrid_query.contains("/Users/demo/docs/report.pdf"));
    }

    #[test]
    fn degraded_hybrid_renders_banner_and_snippet_column() {
        let mut browser = AssetBrowser {
            mode: Some(Mode::Hybrid),
            ..AssetBrowser::default()
        };
        browser.search.set_result_for_test(
            Mode::Hybrid,
            Ok(Results {
                files: vec![Hit {
                    name: Some("notes.md".into()),
                    abs_path: "/tmp/notes.md".into(),
                    snippet: Some("line1\nline2   line3".into()),
                }],
                answer: Some("### Fallback\n\n- **item** `code`".into()),
                degraded: true,
                graph_status: Some("degraded_busy".into()),
            }),
        );
        let context = egui::Context::default();
        crate::install_chinese_font(&context);
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 560.0),
                )),
                ..Default::default()
            },
            |ui| {
                let _ = browser.results(ui, Mode::Hybrid, true);
            },
        );
        output.textures_delta.clear();
    }

    #[test]
    fn scan_polling_reports_queued_and_finishes_when_idle() {
        let context = egui::Context::default();
        let (scan_tx, scan_rx) = std::sync::mpsc::channel();
        let (health_tx, health_rx) = std::sync::mpsc::channel();
        let mut browser = AssetBrowser {
            scan_state: ScanState::Submitting {
                name: "guide.pdf".into(),
                receiver: scan_rx,
            },
            ..AssetBrowser::default()
        };
        // While still submitting
        let status = browser.scan_status(&context).unwrap();
        assert!(status.contains("guide.pdf"));

        // Scan accepted with queued=2 -> enters Polling
        scan_tx.send(Ok(2)).unwrap();
        let status = browser.scan_status(&context).unwrap();
        assert!(status.contains("guide.pdf"));
        assert!(status.contains('2'));
        assert!(matches!(browser.scan_state, ScanState::Polling { .. }));

        // Inject health response showing queued=0, active=0 -> Finished
        if let ScanState::Polling { in_flight, .. } = &mut browser.scan_state {
            *in_flight = Some(health_rx);
        }
        health_tx
            .send(Ok(Health {
                status: "ok".into(),
                assets: 100,
                queued: 0,
                active: 0,
                tarmac: None,
                idle_scan: None,
            }))
            .unwrap();
        let status = browser.scan_status(&context).unwrap();
        assert!(status.contains("guide.pdf"));
        assert!(matches!(browser.scan_state, ScanState::Finished(_)));
        assert_eq!(browser.health.as_ref().unwrap().as_ref().unwrap().assets, 100);
    }

    #[test]
    fn scan_polling_prevents_concurrent_health_storm_and_respects_error_limit() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::{
                Arc,
                atomic::{AtomicUsize, Ordering},
                mpsc,
            },
            thread,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let accepted_server = Arc::clone(&accepted);
        let (release_tx, release_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "expected one /health request");
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            };
            accepted_server.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 512];
            let _ = socket.read(&mut buf);
            // Hold response until test verifies repeated frames did not spawn extra requests
            release_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let body = r#"{"status":"ok","assets":42,"queued":0,"active":0}"#;
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            // Ensure no second stray connection arrives
            thread::sleep(Duration::from_millis(30));
            assert!(
                matches!(listener.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
                "no concurrent second /health poll should be spawned"
            );
        });

        let context = egui::Context::default();
        let now = Instant::now();
        let mut browser = AssetBrowser {
            client: Client::with_endpoint(format!("http://{addr}")),
            scan_state: ScanState::Polling {
                name: "deck.pdf".into(),
                queued: 1,
                started_at: now,
                next_poll_at: now - Duration::from_secs(1),
                in_flight: None,
                consecutive_errors: 0,
            },
            ..AssetBrowser::default()
        };

        // Call scan_status 10 times across rapid UI frames while the single /health call is blocked
        for _ in 0..10 {
            let status = browser.scan_status(&context).unwrap();
            assert!(status.contains("deck.pdf"));
            assert!(matches!(
                browser.scan_state,
                ScanState::Polling {
                    in_flight: Some(_),
                    ..
                }
            ));
        }

        release_tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !matches!(browser.scan_state, ScanState::Finished(_)) {
            assert!(Instant::now() < deadline, "polling did not finish");
            let _ = browser.scan_status(&context);
            thread::sleep(Duration::from_millis(2));
        }
        server.join().unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), 1);

        // Verify consecutive error cap stops polling cleanly
        let mut err_browser = AssetBrowser {
            scan_state: ScanState::Polling {
                name: "broken.pdf".into(),
                queued: 3,
                started_at: Instant::now(),
                next_poll_at: Instant::now() + Duration::from_secs(60),
                in_flight: None,
                consecutive_errors: 0,
            },
            ..AssetBrowser::default()
        };
        for attempt in 1..=SCAN_POLL_MAX_ERRORS {
            let (tx, rx) = mpsc::channel();
            tx.send(Err(Error::Offline)).unwrap();
            if let ScanState::Polling { in_flight, .. } = &mut err_browser.scan_state {
                *in_flight = Some(rx);
            }
            let _ = err_browser.scan_status(&context);
            if attempt < SCAN_POLL_MAX_ERRORS {
                assert!(matches!(err_browser.scan_state, ScanState::Polling { .. }));
            } else {
                assert!(matches!(err_browser.scan_state, ScanState::Finished(_)));
            }
        }
    }

    #[test]
    fn fast_esc_cancels_first_then_clears_query_without_looping() {
        let context = egui::Context::default();
        crate::install_chinese_font(&context);
        let mut browser = AssetBrowser {
            mode: Some(Mode::Fast),
            fast_query: "hello".into(),
            ..AssetBrowser::default()
        };
        browser
            .search
            .set_input(Some(Mode::Fast), "hello", Instant::now());
        assert!(browser.search.loading(Mode::Fast));

        let run_toolbar = |browser: &mut AssetBrowser, events: Vec<egui::Event>| {
            let mut focus = false;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(720.0, 480.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let _ = browser.toolbar(ui, Mode::Fast, &mut focus, true);
                },
            );
            output.textures_delta.clear();
        };

        let esc_event = || {
            vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        };

        // First Esc: cancels in-flight/debounced Fast search, preserves query, does NOT re-arm
        run_toolbar(&mut browser, esc_event());
        assert!(!browser.search.loading(Mode::Fast));
        assert_eq!(browser.fast_query, "hello");

        // Next idle frame: must remain un-armed (no infinite restart loop)
        run_toolbar(&mut browser, vec![]);
        assert!(!browser.search.loading(Mode::Fast));
        assert_eq!(browser.fast_query, "hello");

        // Second Esc: clears the query cleanly
        run_toolbar(&mut browser, esc_event());
        assert!(browser.fast_query.is_empty());
        assert!(!browser.search.loading(Mode::Fast));
    }

    #[test]
    fn focused_search_input_enter_never_opens_selected_file() {
        let sample_results = || Results {
            files: vec![Hit {
                name: Some("doc.md".into()),
                abs_path: "/tmp/doc.md".into(),
                snippet: Some("excerpt".into()),
            }],
            answer: Some("Existing answer".into()),
            degraded: false,
            graph_status: Some("success".into()),
        };

        // Case 1: Hybrid focused with empty query and an existing selected row
        // Case 2: Hybrid focused while loading with an existing selected row
        // Case 3: Fast focused with empty query and an existing selected row
        for (mode, query, start_loading) in [
            (Mode::Hybrid, "", false),
            (Mode::Hybrid, "pending question", true),
            (Mode::Fast, "", false),
        ] {
            let context = egui::Context::default();
            crate::install_chinese_font(&context);
            let mut browser = AssetBrowser {
                mode: Some(mode),
                selected: Some(0),
                ..AssetBrowser::default()
            };
            match mode {
                Mode::Fast => browser.fast_query = query.into(),
                Mode::Hybrid => browser.hybrid_query = query.into(),
            }
            browser
                .search
                .set_result_for_test(mode, Ok(sample_results()));
            if start_loading {
                let now = Instant::now();
                browser.search.set_input(Some(mode), query, now);
                browser.search.submit_mode(mode, now + Duration::from_secs(60), false);
                assert!(browser.search.loading(mode));
            }

            // Frame 1: focus the search input box
            let mut focus = true;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(720.0, 480.0),
                    )),
                    ..Default::default()
                },
                |ui| {
                    let _ = browser.toolbar(ui, mode, &mut focus, true);
                    let _ = browser.results(ui, mode, true);
                },
            );
            output.textures_delta.clear();
            assert!(context.memory(|m| m.has_focus(query_input_id(mode))));

            // Frame 2: press Enter while search input is focused
            let mut action_via_flow = None;
            let mut action_direct = None;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(720.0, 480.0),
                    )),
                    events: vec![egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ui| {
                    let submitted = browser.toolbar(ui, mode, &mut focus, true);
                    action_via_flow = browser.results(ui, mode, !submitted);
                },
            );
            output.textures_delta.clear();
            assert!(
                action_via_flow.is_none(),
                "Enter in focused {mode:?} input (loading={start_loading}, query={query:?}) must not open selected file"
            );
            assert!(
                context.memory(|m| m.has_focus(query_input_id(mode))),
                "focus should stay in {mode:?} input when Enter is pressed on empty/loading box"
            );

            // Frame 3: defense-in-depth — even if results() receives allow_keys=true while input is focused
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(720.0, 480.0),
                    )),
                    events: vec![egui::Event::Key {
                        key: egui::Key::Enter,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers: egui::Modifiers::NONE,
                    }],
                    ..Default::default()
                },
                |ui| {
                    action_direct = browser.results(ui, mode, true);
                },
            );
            output.textures_delta.clear();
            assert!(
                action_direct.is_none(),
                "results() must also ignore Enter while {mode:?} search input has focus"
            );
        }
    }
}
