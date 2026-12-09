//! Chatting with a model in plain words.
//!
//! The app could already talk to an agent through the canvas chat face, but
//! that face belongs to a terminal node and needs an agent program installed
//! and logged in. This is the other half: the key the person saved for
//! pictures, asked a question in writing and answering in writing.
//!
//! ponytail: Gemini only, because that is the key store's text-capable
//! provider today. Another provider joins by choosing a transport here, the
//! way canvas::generate chooses one.

use omniget_canvas_core::canvas::media::gemini::{GeminiTransport, TextModel, Turn};

fn provider() -> Result<GeminiTransport, String> {
    GeminiTransport::configured().ok_or_else(|| "PROVIDER_NOT_CONFIGURED".to_string())
}

#[tauri::command(root = "omniget_ipc")]
pub async fn ai_chat_models() -> Result<Vec<TextModel>, String> {
    provider()?.text_models().await
}

#[tauri::command(root = "omniget_ipc")]
pub async fn ai_chat_say(model: String, turns: Vec<Turn>) -> Result<String, String> {
    provider()?.say(&model, &turns).await
}
