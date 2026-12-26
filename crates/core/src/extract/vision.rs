//! Image transcription by the vision role (`prompts/transcribe/v1.md`). The image goes to
//! the provider, so only files the user added reach this (spec §11).

use std::ops::ControlFlow;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::pricing::Pricing;
use crate::provider::{FinishReason, Message, Provider, RoleConfig};
use crate::telemetry::{TraceContext, TraceRecord, traced_chat};

use super::ExtractError;

/// The transcription prompt. Built into the binary so a missing file can never change
/// what is sent; a new prompt is a new file (`v2.md`) and a new version id.
pub const TRANSCRIBE_PROMPT: &str = include_str!("../../../../prompts/transcribe/v1.md");

/// Recorded in every request, trace and cassette key built from `TRANSCRIBE_PROMPT`.
pub const TRANSCRIBE_PROMPT_VERSION: &str = "transcribe-v1";

/// Sends one image and returns its text plus the call's trace record, which comes back
/// on failure too.
pub fn transcribe(
    provider: &Provider,
    vision: &RoleConfig,
    image: &[u8],
    mime_type: &str,
    context: &TraceContext,
    pricing: &Pricing,
) -> (Result<String, ExtractError>, TraceRecord) {
    let message = Message::user_with_image(TRANSCRIBE_PROMPT, mime_type, STANDARD.encode(image));
    let mut request = vision.request(vec![message]);
    request.prompt_version = Some(TRANSCRIBE_PROMPT_VERSION.to_string());

    // Nobody watches a transcription stream; Stop reaches it through the provider's
    // `with_stop_check`.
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
