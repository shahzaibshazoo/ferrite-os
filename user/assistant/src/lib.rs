//! Graphical local AI assistant application (`assistant`).
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use fe_abi::input::{KEY_BACKSPACE, KEY_ENTER, KEY_KPENTER};
use fe_ai::chat::{ChatMessage, ChatTemplate, Role, format_chat};
use fe_ai::sampler::SampleParams;
use fe_ai::transformer::TransformerModel;
use fe_font::{Align, Ellipsis, LayoutOptions, TextStyle, Wrap, layout_text};
use fe_gfx::{Color, Point, RectF};
use fe_ui::{App, KeyAction, Ui, UiEvent};
use fe_ulib::io::{Read, Write};
use fe_ulib::net::TcpStream;

/// Backend abstraction allowing `AssistantApp` to query `aid` or run a local `TransformerModel`.
pub trait AssistantBackend {
    fn status_label(&self) -> String;
    fn complete(
        &mut self,
        history: &[ChatMessage],
        max_tokens: usize,
        temperature: f32,
    ) -> Result<String, String>;
}

/// Live client communicating with `aid` over loopback HTTP (`127.0.0.1:11434`).
pub struct AidHttpBackend {
    pub host: String,
}

impl AidHttpBackend {
    pub fn new(host: String) -> Self {
        Self { host }
    }
}

impl AssistantBackend for AidHttpBackend {
    fn status_label(&self) -> String {
        format!("Daemon: {}", self.host)
    }

    fn complete(
        &mut self,
        history: &[ChatMessage],
        max_tokens: usize,
        temperature: f32,
    ) -> Result<String, String> {
        let last = history
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| m.content.as_str())
            .unwrap_or("");
        let mut esc = String::with_capacity(last.len());
        for ch in last.chars() {
            match ch {
                '"' => esc.push_str("\\\""),
                '\\' => esc.push_str("\\\\"),
                '\n' => esc.push_str("\\n"),
                c => esc.push(c),
            }
        }
        let body = format!(
            "{{\"message\":\"{esc}\",\"max_tokens\":{max_tokens},\"temperature\":{temperature:.3}}}"
        );
        let mut stream =
            TcpStream::connect(self.host.as_str()).map_err(|e| format!("aid unreachable: {e}"))?;
        let req = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.host,
            body.len()
        );
        stream
            .write_all(req.as_bytes())
            .map_err(|e| format!("write error: {e}"))?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => raw.extend_from_slice(&buf[..n]),
                Err(e) => return Err(format!("read error: {e}")),
            }
        }
        let text = String::from_utf8_lossy(&raw).to_string();
        let payload = text
            .find("\r\n\r\n")
            .map(|idx| &text[idx + 4..])
            .unwrap_or(&text);
        if !text.starts_with("HTTP/1.1 200") {
            return Err(format!("aid returned error: {payload}"));
        }
        extract_json_field(payload, "reply").ok_or_else(|| payload.to_string())
    }
}

fn extract_json_field(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = json.find(&needle)?;
    let rest = &json[pos + needle.len()..];
    let colon = rest.find(':')?;
    let mut chars = rest[colon + 1..].trim_start().chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut esc = false;
    for ch in chars {
        if esc {
            match ch {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

/// In-process GGUF backend used for `--model` direct mode and deterministic UI tests.
pub struct LocalModelBackend {
    pub name: String,
    pub model: TransformerModel,
    pub threads: usize,
}

impl AssistantBackend for LocalModelBackend {
    fn status_label(&self) -> String {
        format!("Local GGUF: {}", self.name)
    }

    fn complete(
        &mut self,
        history: &[ChatMessage],
        max_tokens: usize,
        temperature: f32,
    ) -> Result<String, String> {
        let prompt = format_chat(ChatTemplate::ChatMl, history);
        let params = SampleParams {
            temperature,
            ..SampleParams::default()
        };
        let (text, ids) = self
            .model
            .generate(&prompt, max_tokens, params, self.threads)
            .map_err(|e| format!("{e}"))?;
        if text.is_empty() {
            Ok(format!("[{} token(s)]", ids.len()))
        } else {
            Ok(text)
        }
    }
}

pub struct AssistantApp {
    backend: Box<dyn AssistantBackend>,
    messages: Vec<ChatMessage>,
    input: String,
    temperature: f32,
    max_tokens: usize,
    status: String,
    status_is_err: bool,
}

impl AssistantApp {
    pub fn new(backend: Box<dyn AssistantBackend>) -> Self {
        let status = backend.status_label();
        Self {
            backend,
            messages: Vec::new(),
            input: String::new(),
            temperature: 0.0,
            max_tokens: 32,
            status,
            status_is_err: false,
        }
    }

    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages
    }

    pub fn input(&self) -> &str {
        &self.input
    }

    fn send_current(&mut self) {
        let trimmed = self.input.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        self.messages.push(ChatMessage {
            role: Role::User,
            content: trimmed,
        });
        self.input.clear();
        match self
            .backend
            .complete(&self.messages, self.max_tokens, self.temperature)
        {
            Ok(reply) => {
                self.messages.push(ChatMessage {
                    role: Role::Assistant,
                    content: reply,
                });
                self.status = self.backend.status_label();
                self.status_is_err = false;
            }
            Err(err) => {
                self.status = err;
                self.status_is_err = true;
            }
        }
    }

    fn draw_text(
        ui: &mut Ui<'_>,
        rect: RectF,
        text: &str,
        style: TextStyle,
        color: Color,
        align: Align,
        wrap: Wrap,
    ) {
        let style = style.color(color.premultiplied());
        let opts = LayoutOptions {
            max_width: Some(rect.w.max(1.0)),
            align,
            wrap,
            ellipsis: Ellipsis::End,
            ..LayoutOptions::default()
        };
        let measured = layout_text(ui.font_set(), text, style, &opts);
        let ty = if wrap == Wrap::None {
            rect.y + ((rect.h - measured.height() as f32) * 0.5).max(0.0)
        } else {
            rect.y + 4.0
        };
        ui.painter()
            .text_layout(Point::new(rect.x, ty), text, style, &opts);
    }

    fn draw_button(
        ui: &mut Ui<'_>,
        id_salt: (&str, u32),
        rect: RectF,
        label: &str,
        active: bool,
    ) -> bool {
        let colors = *ui.colors();
        let metrics = *ui.metrics();
        let id = ui.make_id(id_salt);
        let resp = ui.interact(id, rect, true);
        ui.record_widget(id, "button", label, rect);
        let (bg, fg, border) = if active {
            (colors.accent, colors.on_accent, colors.accent)
        } else if resp.hovered || resp.pressed {
            (colors.surface3, colors.text, colors.line_strong)
        } else {
            (colors.surface, colors.text, colors.line)
        };
        {
            let mut p = ui.painter();
            p.fill_round_rect(rect, metrics.radius_control, bg);
            p.stroke_round_rect(rect, metrics.radius_control, 1.0, border);
        }
        Self::draw_text(
            ui,
            RectF::new(rect.x + 6.0, rect.y, (rect.w - 12.0).max(8.0), rect.h),
            label,
            ui.fonts().strong,
            fg,
            Align::Center,
            Wrap::None,
        );
        if resp.clicked {
            ui.request_repaint();
            true
        } else {
            false
        }
    }
}

impl App for AssistantApp {
    fn on_event(&mut self, event: &UiEvent) {
        if let UiEvent::Text(text) = event {
            for ch in text.chars() {
                if !ch.is_control() {
                    self.input.push(ch);
                }
            }
        } else if let UiEvent::Key(ev) = event
            && matches!(ev.action, KeyAction::Pressed | KeyAction::Repeated)
        {
            match ev.code {
                KEY_BACKSPACE => {
                    self.input.pop();
                }
                KEY_ENTER | KEY_KPENTER => {
                    self.send_current();
                }
                _ => {}
            }
        }
    }

    fn update(&mut self, ui: &mut Ui<'_>) {
        let colors = *ui.colors();
        let sz = ui.window_size();
        let vp = RectF::new(0.0, 0.0, sz.w, sz.h);

        {
            let mut p = ui.painter();
            p.fill_rect(vp, colors.surface);
        }

        // Top toolbar
        let top_y = 10.0;
        Self::draw_text(
            ui,
            RectF::new(14.0, top_y, (vp.w - 370.0).max(120.0), 30.0),
            &self.status,
            ui.fonts().strong,
            if self.status_is_err {
                colors.danger_text
            } else {
                colors.text
            },
            Align::Left,
            Wrap::None,
        );

        let presets = [("Greedy", 0.0f32), ("Balanced", 0.5), ("Creative", 0.8)];
        let mut bx = (vp.w - 350.0).max(140.0);
        for (idx, (lbl, t)) in presets.iter().enumerate() {
            if Self::draw_button(
                ui,
                ("temp", idx as u32),
                RectF::new(bx, top_y, 82.0, 28.0),
                lbl,
                (self.temperature - *t).abs() < 0.05,
            ) {
                self.temperature = *t;
            }
            bx += 88.0;
        }
        if Self::draw_button(
            ui,
            ("clear", 0),
            RectF::new(bx, top_y, 70.0, 28.0),
            "Clear",
            false,
        ) {
            self.messages.clear();
        }

        // Transcript panel
        let chat_rect = RectF::new(
            12.0,
            48.0,
            (vp.w - 24.0).max(200.0),
            (vp.h - 114.0).max(120.0),
        );
        {
            let mut p = ui.painter();
            p.fill_round_rect(chat_rect, 8.0, colors.surface2);
            p.stroke_round_rect(chat_rect, 8.0, 1.0, colors.line);
        }

        if self.messages.is_empty() {
            Self::draw_text(
                ui,
                RectF::new(
                    chat_rect.x + 16.0,
                    chat_rect.y + 16.0,
                    chat_rect.w - 32.0,
                    40.0,
                ),
                "Type a prompt below and press Enter or click Send to run local inference.",
                ui.fonts().body,
                colors.text2,
                Align::Left,
                Wrap::Word,
            );
        } else {
            let mut cy = chat_rect.y + 10.0;
            for msg in &self.messages {
                if cy + 44.0 > chat_rect.y + chat_rect.h {
                    break;
                }
                let is_user = msg.role == Role::User;
                let bubble = RectF::new(chat_rect.x + 10.0, cy, chat_rect.w - 20.0, 46.0);
                {
                    let mut p = ui.painter();
                    p.fill_round_rect(
                        bubble,
                        6.0,
                        if is_user {
                            colors.accent_soft
                        } else {
                            colors.surface
                        },
                    );
                    p.stroke_round_rect(bubble, 6.0, 1.0, colors.line);
                }
                let prefix = if is_user { "You: " } else { "Assistant: " };
                let line = format!("{prefix}{}", msg.content);
                Self::draw_text(
                    ui,
                    RectF::new(
                        bubble.x + 10.0,
                        bubble.y + 4.0,
                        bubble.w - 20.0,
                        bubble.h - 8.0,
                    ),
                    &line,
                    ui.fonts().body,
                    colors.text,
                    Align::Left,
                    Wrap::Word,
                );
                cy += 54.0;
            }
        }

        // Bottom prompt bar
        let bar_y = vp.h - 52.0;
        let input_rect = RectF::new(12.0, bar_y, (vp.w - 116.0).max(160.0), 38.0);
        {
            let mut p = ui.painter();
            p.fill_round_rect(input_rect, 6.0, colors.surface3);
            p.stroke_round_rect(input_rect, 6.0, 1.0, colors.line_strong);
        }
        let display_text = if self.input.is_empty() {
            "Ask local AI..."
        } else {
            self.input.as_str()
        };
        Self::draw_text(
            ui,
            RectF::new(
                input_rect.x + 10.0,
                input_rect.y,
                input_rect.w - 20.0,
                input_rect.h,
            ),
            display_text,
            ui.fonts().body,
            if self.input.is_empty() {
                colors.text3
            } else {
                colors.text
            },
            Align::Left,
            Wrap::None,
        );

        if Self::draw_button(
            ui,
            ("send", 0),
            RectF::new(vp.w - 94.0, bar_y, 82.0, 38.0),
            "Send",
            true,
        ) {
            self.send_current();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fe_ai::transformer::build_tiny_test_gguf;
    use fe_ui::testing::{InputScript, TestApp, TestConfig};

    #[test]
    fn assistant_ui_types_prompt_and_generates_reply_from_gguf() {
        let gguf = build_tiny_test_gguf().unwrap();
        let model = TransformerModel::from_gguf_bytes(&gguf).unwrap();
        let backend = LocalModelBackend {
            name: String::from("tiny.gguf"),
            model,
            threads: 1,
        };
        let app = AssistantApp::new(Box::new(backend));
        let mut harness = TestApp::new(app, TestConfig::new(720.0, 500.0)).unwrap();

        let script = InputScript::new().type_text("hi").click_label("Send");
        harness.run_script(&script).unwrap();

        assert_eq!(harness.app().messages().len(), 2);
        assert_eq!(harness.app().messages()[0].role, Role::User);
        assert_eq!(harness.app().messages()[0].content, "hi");
        assert_eq!(harness.app().messages()[1].role, Role::Assistant);
        assert!(!harness.app().messages()[1].content.is_empty());
    }
}
