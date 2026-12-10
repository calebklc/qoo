//! Minimal markdown → ratatui `Text` renderer for the mission feed: headings,
//! bold/italic, inline & fenced code, lists, block quotes and links.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};

#[derive(Default)]
struct Renderer {
    lines: Vec<Line<'static>>,
    cur: Vec<Span<'static>>,
    bold: bool,
    italic: bool,
    in_link: bool,
    prefix: String,
    list_stack: Vec<Option<u64>>,
    quote_depth: usize,
    in_code_block: bool,
}

impl Renderer {
    fn style(&self) -> Style {
        let mut s = Style::default();
        if self.bold {
            s = s.add_modifier(Modifier::BOLD);
        }
        if self.italic {
            s = s.add_modifier(Modifier::ITALIC);
        }
        if self.in_link {
            s = s.fg(Color::Cyan).add_modifier(Modifier::UNDERLINED);
        }
        s
    }

    fn flush_line(&mut self) {
        let mut spans = Vec::new();
        let prefix = self.current_prefix();
        if !prefix.is_empty() {
            spans.push(Span::styled(prefix, Style::default().fg(Color::DarkGray)));
        }
        spans.append(&mut self.cur);
        self.lines.push(Line::from(spans));
    }

    fn current_prefix(&self) -> String {
        let mut p = String::new();
        for _ in 0..self.quote_depth {
            p.push_str("│ ");
        }
        p.push_str(&self.prefix);
        p
    }

    fn push_text(&mut self, text: &str) {
        if self.in_code_block {
            for (i, line) in text.split('\n').enumerate() {
                if i > 0 {
                    self.flush_line();
                }
                if !line.is_empty() {
                    self.cur.push(Span::styled(
                        line.to_string(),
                        Style::default().fg(Color::Yellow),
                    ));
                }
            }
            return;
        }
        let style = self.style();
        // Split on newlines so each becomes its own rendered line.
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                self.flush_line();
            }
            if !part.is_empty() {
                self.cur.push(Span::styled(part.to_string(), style));
            }
        }
    }
}

pub fn render(markdown: &str) -> Text<'static> {
    let mut r = Renderer::default();
    let parser = Parser::new(markdown);
    for event in parser {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { level, .. } => {
                    r.bold = true;
                    r.prefix = heading_prefix(level);
                }
                Tag::BlockQuote(_) => {
                    r.quote_depth += 1;
                }
                Tag::CodeBlock(kind) => {
                    r.in_code_block = true;
                    if let CodeBlockKind::Fenced(lang) = kind {
                        if !lang.is_empty() {
                            r.cur.push(Span::styled(
                                format!("```{lang}"),
                                Style::default().fg(Color::DarkGray),
                            ));
                            r.flush_line();
                        }
                    }
                }
                Tag::List(start) => {
                    r.list_stack.push(start);
                }
                Tag::Item => {
                    let marker = match r.list_stack.last_mut() {
                        Some(Some(n)) => {
                            let m = format!("{n}. ");
                            *n += 1;
                            m
                        }
                        _ => "• ".to_string(),
                    };
                    r.prefix = marker;
                }
                Tag::Emphasis => r.italic = true,
                Tag::Strong => r.bold = true,
                Tag::Link { .. } => {
                    r.in_link = true;
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    r.flush_line();
                    r.lines.push(Line::from(""));
                }
                TagEnd::Heading(_) => {
                    r.flush_line();
                    r.bold = false;
                    r.prefix.clear();
                    r.lines.push(Line::from(""));
                }
                TagEnd::BlockQuote(_) => {
                    r.flush_line();
                    r.quote_depth = r.quote_depth.saturating_sub(1);
                }
                TagEnd::CodeBlock => {
                    r.flush_line();
                    r.in_code_block = false;
                    r.lines.push(Line::from(""));
                }
                TagEnd::List(_) => {
                    r.list_stack.pop();
                    r.prefix.clear();
                }
                TagEnd::Item => {
                    r.flush_line();
                    r.prefix.clear();
                }
                TagEnd::Emphasis => r.italic = false,
                TagEnd::Strong => r.bold = false,
                TagEnd::Link => r.in_link = false,
                _ => {}
            },
            Event::Text(text) => r.push_text(&text),
            Event::Code(code) => {
                r.cur.push(Span::styled(
                    format!("`{code}`"),
                    Style::default().fg(Color::Yellow),
                ));
            }
            Event::SoftBreak => r.flush_line(),
            Event::HardBreak => r.flush_line(),
            Event::Rule => {
                r.lines.push(Line::from(Span::styled(
                    "─".repeat(40),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            _ => {}
        }
    }
    if !r.cur.is_empty() {
        r.flush_line();
    }
    // Trim trailing blank lines.
    while r.lines.last().map(|l| l.width() == 0).unwrap_or(false) {
        r.lines.pop();
    }
    Text::from(r.lines)
}

fn heading_prefix(level: HeadingLevel) -> String {
    let n = match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    };
    format!("{} ", "#".repeat(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_headings_and_emphasis() {
        let text = render("# Title\n\nSome **bold** and *italic* text.");
        let plain: Vec<String> = text.lines.iter().map(|l| l.to_string()).collect();
        assert!(plain.iter().any(|l| l.contains("# Title")));
        assert!(plain.iter().any(|l| l.contains("bold")));
        // Bold span carries the modifier.
        let bold_span = text
            .lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.contains("bold"))
            .unwrap();
        assert!(bold_span.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn renders_code_and_lists() {
        let text = render("- one\n- two\n\n```rust\nfn main() {}\n```");
        let plain: Vec<String> = text.lines.iter().map(|l| l.to_string()).collect();
        assert!(plain.iter().any(|l| l.contains("• one")));
        assert!(plain.iter().any(|l| l.contains("• two")));
        assert!(plain.iter().any(|l| l.contains("fn main()")));
    }

    #[test]
    fn cjk_content_survives() {
        let text = render("## 目標\n\n實作**登入**流程。");
        let plain: Vec<String> = text.lines.iter().map(|l| l.to_string()).collect();
        assert!(plain.iter().any(|l| l.contains("目標")));
        assert!(plain.iter().any(|l| l.contains("登入")));
    }

    #[test]
    fn renders_links_cyan_underlined() {
        let text = render("See [the docs](https://example.com) now.");
        let link_span = text
            .lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.contains("the docs"))
            .unwrap();
        assert!(link_span.style.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(link_span.style.fg, Some(Color::Cyan));
    }
}
