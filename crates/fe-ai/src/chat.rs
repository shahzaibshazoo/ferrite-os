//! Chat message templates (`ChatML`, `Llama3`, and `Plain`).

use alloc::format;
use alloc::string::String;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: Role,
    pub content: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatTemplate {
    ChatMl,
    Llama3,
    Plain,
}

/// Format a conversation history into a prompt ready for assistant completion.
pub fn format_chat(template: ChatTemplate, messages: &[ChatMessage]) -> String {
    let mut out = String::new();
    match template {
        ChatTemplate::ChatMl => {
            for m in messages {
                out.push_str(&format!(
                    "<|im_start|>{}\n{}<|im_end|>\n",
                    m.role.as_str(),
                    m.content
                ));
            }
            out.push_str("<|im_start|>assistant\n");
        }
        ChatTemplate::Llama3 => {
            for m in messages {
                out.push_str(&format!(
                    "<|start_header_id|>{}<|end_header_id|>\n\n{}<|eot_id|>",
                    m.role.as_str(),
                    m.content
                ));
            }
            out.push_str("<|start_header_id|>assistant<|end_header_id|>\n\n");
        }
        ChatTemplate::Plain => {
            for m in messages {
                out.push_str(&format!("{}: {}\n", m.role.as_str(), m.content));
            }
            out.push_str("assistant: ");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn chatml_formats_roles_and_generation_prompt() {
        let msgs = [
            ChatMessage {
                role: Role::System,
                content: "Be concise.".to_string(),
            },
            ChatMessage {
                role: Role::User,
                content: "Hi".to_string(),
            },
        ];
        let p = format_chat(ChatTemplate::ChatMl, &msgs);
        assert!(p.contains("<|im_start|>system\nBe concise.<|im_end|>"));
        assert!(p.ends_with("<|im_start|>assistant\n"));
    }
}
