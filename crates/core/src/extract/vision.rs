//! Image transcription by the vision role (spec §7.2), with the prompt file
//! `prompts/transcribe/v1.md`. The image is sent to the provider, so callers only reach
//! this for files the user added, and the UI says so (spec §11).

use std::ops::ControlFlow;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::pricing::Pricing;
use crate::provider::{FinishReason, LlmProvider, Message, RoleConfig};
use crate::telemetry::{TraceContext, TraceRecord, traced_chat};

use super::ExtractError;

/// The transcription prompt. Built into the binary so a missing file can never change
/// what is sent; a new prompt is a new file (`v2.md`) and a new version id.
pub const TRANSCRIBE_PROMPT: &str = include_str!("../../../../prompts/transcribe/v1.md");

/// Recorded in every request, trace and cassette key built from `TRANSCRIBE_PROMPT`.
pub const TRANSCRIBE_PROMPT_VERSION: &str = "transcribe-v1";

/// Sends one image to the vision role and returns its transcription, plus the trace
/// record of the call for the caller to store (it is returned on failure too).
///
/// `mime_type` is the image's type as sent, for example `image/jpeg`.
pub fn transcribe(
    provider: &dyn LlmProvider,
    vision: &RoleConfig,
    image: &[u8],
    mime_type: &str,
    context: &TraceContext,
    pricing: &Pricing,
) -> (Result<String, ExtractError>, TraceRecord) {
    let message = Message::user_with_image(TRANSCRIBE_PROMPT, mime_type, STANDARD.encode(image));
    let mut request = vision.request(vec![message]);
    request.prompt_version = Some(TRANSCRIBE_PROMPT_VERSION.to_string());

    // Nobody watches a transcription stream, so no token callback is needed.
    let (outcome, record) = traced_chat(
        provider,
        &request,
        &mut |_| ControlFlow::Continue(()),
        context,
        pricing,
    );

    let result = match outcome {
        // A reply cut off at max_tokens is missing the end of the document. Caching it
        // would hide that for good, so it is an error (traced as `length`).
        Ok(response) if response.finish_reason == FinishReason::Length => {
            Err(ExtractError::TranscriptionCutOff)
        }
        Ok(response) => Ok(response.content.trim().to_string()),
        Err(error) => Err(ExtractError::Provider(error)),
    };
    (result, record)
}
