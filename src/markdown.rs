//! Lightweight zero-dependency Markdown renderer for AI answers.
//! Keeps every rendered block selectable (`Label::selectable(true)`).

use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Stroke, TextFormat,
    text::LayoutJob,
};

use crate::design;

#[derive(Debug, PartialEq, Eq)]
pub enum Block {
    Heading {
        level: u8,
        text: String,
    },
    Paragraph(String),
    BulletList(Vec<(usize, String)>),
    NumberedList(Vec<(usize, String, String)>),
    BlockQuote(String),
    CodeBlock {
        language: String,
        code: String,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Rule,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InlineSpan<'a> {
    Plain(&'a str),
    Bold(&'a str),
    Code(&'a str),
    Italic(&'a str),
}

pub fn parse_blocks(input: &str) -> Vec<Block> {
    let lines: Vec<&str> = input.lines().collect();
    let mut blocks = Vec::new();
    let mut index = 0;

    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            index += 1;
            continue;
        }

        // Fenced code block
        if let Some(rest) = trimmed.strip_prefix("```") {
            let language = rest.trim().to_owned();
            index += 1;
            let mut code_lines = Vec::new();
            while index < lines.len() {
                if lines[index].trim().starts_with("```") {
                    index += 1;
                    break;
                }
                code_lines.push(lines[index]);
                index += 1;
            }
            blocks.push(Block::CodeBlock {
                language,
                code: code_lines.join("\n"),
            });
            continue;
        }

        // Horizontal rule
        if is_horizontal_rule(trimmed) {
            blocks.push(Block::Rule);
            index += 1;
            continue;
        }

        // Heading (#, ##, ### ...)
        if let Some((level, text)) = parse_heading(trimmed) {
            blocks.push(Block::Heading {
                level,
                text: text.to_owned(),
            });
            index += 1;
            continue;
        }

        // Markdown table: header row + separator row
        if index + 1 < lines.len()
            && looks_like_table_row(trimmed)
            && is_table_separator(lines[index + 1].trim())
        {
            let headers = split_table_row(trimmed);
            index += 2;
            let mut rows = Vec::new();
            while index < lines.len() {
                let row_line = lines[index].trim();
                if row_line.is_empty() || !looks_like_table_row(row_line) {
                    break;
                }
                let mut cells = split_table_row(row_line);
                if cells.len() < headers.len() {
                    cells.resize(headers.len(), String::new());
                }
                rows.push(cells);
                index += 1;
            }
            blocks.push(Block::Table { headers, rows });
            continue;
        }

        // Blockquote
        if trimmed.starts_with('>') {
            let mut quote_lines = Vec::new();
            while index < lines.len() {
                let current = lines[index].trim();
                if let Some(rest) = current.strip_prefix('>') {
                    quote_lines.push(rest.strip_prefix(' ').unwrap_or(rest));
                    index += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::BlockQuote(quote_lines.join("\n")));
            continue;
        }

        // Unordered list
        if parse_bullet(line).is_some() {
            let mut items = Vec::new();
            while index < lines.len() {
                if let Some((indent, text)) = parse_bullet(lines[index]) {
                    items.push((indent, text.to_owned()));
                    index += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::BulletList(items));
            continue;
        }

        // Ordered list
        if parse_numbered(line).is_some() {
            let mut items = Vec::new();
            while index < lines.len() {
                if let Some((indent, marker, text)) = parse_numbered(lines[index]) {
                    items.push((indent, marker.to_owned(), text.to_owned()));
                    index += 1;
                } else {
                    break;
                }
            }
            blocks.push(Block::NumberedList(items));
            continue;
        }

        // Paragraph (preserve internal line breaks until next structural block)
        let mut para_lines = vec![line.trim_end()];
        index += 1;
        while index < lines.len() {
            let next = lines[index];
            let next_trimmed = next.trim();
            if next_trimmed.is_empty()
                || next_trimmed.starts_with("```")
                || is_horizontal_rule(next_trimmed)
                || parse_heading(next_trimmed).is_some()
                || next_trimmed.starts_with('>')
                || parse_bullet(next).is_some()
                || parse_numbered(next).is_some()
                || (index + 1 < lines.len()
                    && looks_like_table_row(next_trimmed)
                    && is_table_separator(lines[index + 1].trim()))
            {
                break;
            }
            para_lines.push(next.trim_end());
            index += 1;
        }
        blocks.push(Block::Paragraph(para_lines.join("\n")));
    }

    blocks
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let chars: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    chars.len() >= 3
        && matches!(chars[0], '-' | '*' | '_')
        && chars.iter().all(|&c| c == chars[0])
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if let Some(text) = rest.strip_prefix(' ') {
            return Some((hashes as u8, text.trim()));
        }
    }
    None
}

fn leading_indent(line: &str) -> (usize, &str) {
    let spaces = line
        .bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .map(|b| if b == b'\t' { 2 } else { 1 })
        .sum::<usize>();
    (spaces / 2, line.trim_start())
}

fn parse_bullet(line: &str) -> Option<(usize, &str)> {
    let (indent, rest) = leading_indent(line);
    for prefix in ["- ", "* ", "+ ", "• "] {
        if let Some(text) = rest.strip_prefix(prefix) {
            return Some((indent, text));
        }
    }
    None
}

fn parse_numbered(line: &str) -> Option<(usize, &str, &str)> {
    let (indent, rest) = leading_indent(line);
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let after_digits = &rest[digits..];
    if let Some(text) = after_digits
        .strip_prefix(". ")
        .or_else(|| after_digits.strip_prefix(") "))
    {
        return Some((indent, &rest[..=digits], text));
    }
    None
}

fn looks_like_table_row(trimmed: &str) -> bool {
    trimmed.contains('|') && split_table_row(trimmed).len() >= 2
}

fn is_table_separator(trimmed: &str) -> bool {
    if !trimmed.contains('|') || !trimmed.contains('-') {
        return false;
    }
    let cells = split_table_row(trimmed);
    cells.len() >= 2
        && cells.iter().all(|cell| {
            let s = cell.trim();
            !s.is_empty()
                && s.chars().all(|c| matches!(c, '-' | ':' | ' '))
                && s.contains('-')
        })
}

fn split_table_row(line: &str) -> Vec<String> {
    let inner = line.trim();
    let inner = inner.strip_prefix('|').unwrap_or(inner);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    inner.split('|').map(|cell| cell.trim().to_owned()).collect()
}

pub fn parse_inline(text: &str) -> Vec<InlineSpan<'_>> {
    let mut spans = Vec::new();
    let mut rest = text;

    while !rest.is_empty() {
        let next_special = rest
            .char_indices()
            .find(|(_, ch)| matches!(ch, '`' | '*'))
            .map(|(idx, _)| idx);

        let Some(pos) = next_special else {
            spans.push(InlineSpan::Plain(rest));
            break;
        };

        if pos > 0 {
            spans.push(InlineSpan::Plain(&rest[..pos]));
            rest = &rest[pos..];
        }

        if let Some(after_tick) = rest.strip_prefix('`') {
            if let Some(end) = after_tick.find('`')
                && end > 0
            {
                spans.push(InlineSpan::Code(&after_tick[..end]));
                rest = &after_tick[end + 1..];
                continue;
            }
            spans.push(InlineSpan::Plain("`"));
            rest = after_tick;
            continue;
        }

        if let Some(after_bold) = rest.strip_prefix("**") {
            if let Some(end) = after_bold.find("**")
                && end > 0
            {
                spans.push(InlineSpan::Bold(&after_bold[..end]));
                rest = &after_bold[end + 2..];
                continue;
            }
            spans.push(InlineSpan::Plain("**"));
            rest = after_bold;
            continue;
        }

        if let Some(after_star) = rest.strip_prefix('*') {
            if !after_star.starts_with(char::is_whitespace)
                && let Some(end) = after_star.find('*')
                && end > 0
                && !after_star[..end].ends_with(char::is_whitespace)
            {
                spans.push(InlineSpan::Italic(&after_star[..end]));
                rest = &after_star[end + 1..];
                continue;
            }
            spans.push(InlineSpan::Plain("*"));
            rest = after_star;
            continue;
        }
    }

    spans
}

fn inline_layout_job(text: &str, size: f32, color: Color32, force_bold: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    let regular_family = if force_bold {
        FontFamily::Name("InterfaceSemibold".into())
    } else {
        FontFamily::Proportional
    };
    let bold_family = FontFamily::Name("InterfaceSemibold".into());
    for span in parse_inline(text) {
        match span {
            InlineSpan::Plain(s) => {
                job.append(
                    s,
                    0.0,
                    TextFormat {
                        font_id: FontId::new(size, regular_family.clone()),
                        color,
                        ..Default::default()
                    },
                );
            }
            InlineSpan::Bold(s) => {
                job.append(
                    s,
                    0.0,
                    TextFormat {
                        font_id: FontId::new(size, bold_family.clone()),
                        color,
                        ..Default::default()
                    },
                );
            }
            InlineSpan::Italic(s) => {
                job.append(
                    s,
                    0.0,
                    TextFormat {
                        font_id: FontId::new(size, regular_family.clone()),
                        color,
                        italics: true,
                        ..Default::default()
                    },
                );
            }
            InlineSpan::Code(s) => {
                job.append(
                    s,
                    0.0,
                    TextFormat {
                        font_id: FontId::new((size - 1.0).max(12.0), FontFamily::Monospace),
                        color: Color32::from_rgb(31, 41, 55),
                        background: Color32::from_rgb(234, 238, 244),
                        ..Default::default()
                    },
                );
            }
        }
    }
    job
}

pub fn render(ui: &mut egui::Ui, markdown: &str) {
    let blocks = parse_blocks(markdown);
    for (idx, block) in blocks.iter().enumerate() {
        if idx > 0 {
            ui.add_space(6.0);
        }
        match block {
            Block::Heading { level, text } => {
                let size = match level {
                    1 => 18.0,
                    2 => 16.5,
                    _ => design::BODY,
                };
                if idx > 0 {
                    ui.add_space(4.0);
                }
                let job = inline_layout_job(text, size, design::TEXT, true);
                ui.add(egui::Label::new(job).wrap().selectable(true));
            }
            Block::Paragraph(text) => {
                let job = inline_layout_job(text, design::BODY, design::TEXT, false);
                ui.add(egui::Label::new(job).wrap().selectable(true));
            }
            Block::BulletList(items) => {
                for (indent, text) in items {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let pad = 4.0 + (*indent as f32 * 14.0);
                        ui.add_space(pad);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("•")
                                    .size(design::BODY)
                                    .color(design::ACCENT_TEXT),
                            )
                            .selectable(false),
                        );
                        let job = inline_layout_job(text, design::BODY, design::TEXT, false);
                        ui.add(egui::Label::new(job).wrap().selectable(true));
                    });
                }
            }
            Block::NumberedList(items) => {
                for (indent, marker, text) in items {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let pad = 4.0 + (*indent as f32 * 14.0);
                        ui.add_space(pad);
                        ui.add(
                            egui::Label::new(
                                design::medium(marker, design::BODY).color(design::SECONDARY),
                            )
                            .selectable(true),
                        );
                        let job = inline_layout_job(text, design::BODY, design::TEXT, false);
                        ui.add(egui::Label::new(job).wrap().selectable(true));
                    });
                }
            }
            Block::BlockQuote(text) => {
                egui::Frame::new()
                    .fill(Color32::from_rgb(241, 245, 248))
                    .corner_radius(CornerRadius::same(4))
                    .stroke(Stroke::new(1.0, design::BORDER))
                    .inner_margin(Margin {
                        left: 12,
                        right: 10,
                        top: 6,
                        bottom: 6,
                    })
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        let job = inline_layout_job(text, design::BODY, design::SECONDARY, false);
                        ui.add(egui::Label::new(job).wrap().selectable(true));
                    });
            }
            Block::CodeBlock { language, code } => {
                egui::Frame::new()
                    .fill(Color32::from_rgb(239, 242, 246))
                    .corner_radius(CornerRadius::same(6))
                    .stroke(Stroke::new(1.0, design::BORDER))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if !language.is_empty() {
                            ui.label(
                                egui::RichText::new(language)
                                    .size(design::CAPTION - 1.0)
                                    .color(design::SECONDARY),
                            );
                            ui.add_space(2.0);
                        }
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(code)
                                    .family(FontFamily::Monospace)
                                    .size(design::CAPTION)
                                    .color(Color32::from_rgb(31, 41, 55)),
                            )
                            .wrap()
                            .selectable(true),
                        );
                    });
            }
            Block::Table { headers, rows } => {
                egui::Frame::new()
                    .fill(Color32::WHITE)
                    .corner_radius(CornerRadius::same(4))
                    .stroke(Stroke::new(1.0, design::BORDER))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        egui::Grid::new(("md_table", idx))
                            .num_columns(headers.len())
                            .striped(true)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                for header in headers {
                                    let job = inline_layout_job(
                                        header,
                                        design::CAPTION + 0.5,
                                        design::TEXT,
                                        true,
                                    );
                                    ui.add(egui::Label::new(job).wrap().selectable(true));
                                }
                                ui.end_row();
                                for row in rows {
                                    for cell in row.iter().take(headers.len()) {
                                        let job = inline_layout_job(
                                            cell,
                                            design::CAPTION + 0.5,
                                            design::TEXT,
                                            false,
                                        );
                                        ui.add(egui::Label::new(job).wrap().selectable(true));
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            }
            Block::Rule => {
                ui.separator();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_headings_lists_quotes_code_and_tables() {
        let sample = "\
# 总览
## 重点
这是**加粗**和`inline_code`与*斜体*。
第二行保留换行。

- 第一项
  - 缩进子项
1. 步骤一
2. 步骤二

> 引用内容
> 第二行引用

```rust
let x = 1;
```

| 文件 | 说明 |
| --- | --- |
| `a.md` | **核心**说明 |
";
        let blocks = parse_blocks(sample);
        assert_eq!(
            blocks[0],
            Block::Heading {
                level: 1,
                text: "总览".into()
            }
        );
        assert_eq!(
            blocks[1],
            Block::Heading {
                level: 2,
                text: "重点".into()
            }
        );
        assert_eq!(
            blocks[2],
            Block::Paragraph("这是**加粗**和`inline_code`与*斜体*。\n第二行保留换行。".into())
        );
        assert_eq!(
            blocks[3],
            Block::BulletList(vec![(0, "第一项".into()), (1, "缩进子项".into())])
        );
        assert_eq!(
            blocks[4],
            Block::NumberedList(vec![
                (0, "1.".into(), "步骤一".into()),
                (0, "2.".into(), "步骤二".into()),
            ])
        );
        assert_eq!(
            blocks[5],
            Block::BlockQuote("引用内容\n第二行引用".into())
        );
        assert_eq!(
            blocks[6],
            Block::CodeBlock {
                language: "rust".into(),
                code: "let x = 1;".into()
            }
        );
        assert_eq!(
            blocks[7],
            Block::Table {
                headers: vec!["文件".into(), "说明".into()],
                rows: vec![vec!["`a.md`".into(), "**核心**说明".into()]],
            }
        );

        let spans = parse_inline("看**重要**和`code`与*斜体*");
        assert_eq!(
            spans,
            vec![
                InlineSpan::Plain("看"),
                InlineSpan::Bold("重要"),
                InlineSpan::Plain("和"),
                InlineSpan::Code("code"),
                InlineSpan::Plain("与"),
                InlineSpan::Italic("斜体"),
            ]
        );
    }

    #[test]
    fn renders_all_markdown_blocks_without_panic() {
        let context = egui::Context::default();
        crate::install_chinese_font(&context);
        let md = "### 标题\n\n**加粗** `code`\n\n- 列表\n1. 编号\n\n> 引用\n\n```\ncode\n```\n\n| A | B |\n|---|---|\n| 1 | 2 |\n";
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 480.0),
                )),
                ..Default::default()
            },
            |ui| render(ui, md),
        );
        output.textures_delta.clear();
    }
}
