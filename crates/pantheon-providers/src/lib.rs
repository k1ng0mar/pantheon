//! Provider catalog and fallback chain. Routing stays in the runtime; this
//! crate owns provider construction, model policy types, and streaming.

pub mod adapters;
pub mod auxiliary;
pub mod catalog;
pub mod chain;
pub mod http;
pub mod image;
pub mod model_event;
pub mod small;
pub mod video;
pub mod voice;
pub mod voice_local;

use pantheon_api::model::{AuxiliaryKind, AuxiliaryModel, DefaultModel, ModelPolicy};

pub use crate::catalog::{ApiMode, ModelCost, ModelMeta, ProviderMeta};
pub mod embeddings {
    pub use crate::small::embeddings::*;
}
pub mod error_kind {
    pub use crate::small::error_kind::*;
}
pub mod credential_error {
    pub use crate::small::credential_error::*;
}
pub mod sigv4 {
    pub use crate::small::sigv4::*;
}
pub mod anthropic {
    pub use crate::adapters::anthropic::*;
}
pub mod openai {
    pub use crate::adapters::openai::*;
}
pub mod gemini {
    pub use crate::adapters::gemini::*;
}
pub mod judge {
    pub use crate::auxiliary::judge::*;
}
pub mod vision {
    pub use crate::auxiliary::vision::*;
}
pub mod compress {
    pub use crate::auxiliary::compress::*;
}
pub mod title {
    pub use crate::auxiliary::title::*;
}
pub mod verify {
    pub use crate::auxiliary::verify::*;
}
pub mod distill {
    pub use crate::auxiliary::distill::*;
}
pub mod search_synthesis {
    pub use crate::auxiliary::search_synthesis::*;
}
pub mod mcp_synthesis {
    pub use crate::auxiliary::mcp_synthesis::*;
}
pub mod extraction {
    pub use crate::auxiliary::extraction::*;
}
pub mod rerank {
    pub use crate::auxiliary::rerank::*;
}
pub mod planner {
    pub use crate::auxiliary::planner::*;
}
pub use crate::auxiliary::compress::CompressionClient;
pub use crate::auxiliary::distill::{DistillClient, DISTILL_TIMEOUT_SECS};
pub use crate::auxiliary::extraction::ExtractionClient;
pub use crate::auxiliary::judge::{parse_answer, prompt_for, JudgeClient};
pub use crate::auxiliary::mcp_synthesis::McpSynthesisClient;
pub use crate::auxiliary::one_shot::OneShotClient;
pub use crate::auxiliary::planner::PlannerClient;
pub use crate::auxiliary::rerank::RerankClient;
pub use crate::auxiliary::search_synthesis::SearchSynthesisClient;
pub use crate::auxiliary::title::{TitleGenClient, TITLEGEN_TIMEOUT_SECS};
pub use crate::auxiliary::verify::{parse_verdict, VerifyClient, VerifyRequest, VerifyVerdict};
pub use crate::auxiliary::vision::{
    bound_description, pinned_vision_target, prompt_for as vision_prompt_for, VisionClient,
    VisionRequest, VisionResult, VISION_DESC_MAX_CHARS, VISION_MAX_TOKENS, VISION_TIMEOUT_SECS,
};
pub use crate::chain::ProviderChain;
pub use crate::http::{
    auth_header_pair, http_agent, http_timeout, parse_retry_after, retry_after_secs, ChatTransport,
    HttpTransport, ResolvedModel, ToolChoice, TurnOptions, WireRequest, MAX_RETRY_AFTER_SECS,
};
pub use crate::small::error_kind::{
    classify_provider_error, display_message, retry_after_secs_from_cause, short_snippet,
    ProviderErrorKind,
};
pub use crate::video::{
    bound_summary, extract_frames, native_request_body, parse_native_response,
    prompt_for as video_prompt_for, synthesis_prompt, VideoClient, VideoFrame, VideoRequest,
    VideoSummary, MAX_FRAMES, MAX_VIDEO_BYTES, VIDEO_MAX_TOKENS, VIDEO_SUMMARY_MAX_CHARS,
    VIDEO_TIMEOUT_SECS,
};
pub use crate::voice::{
    list_voices, open_stt, open_tts, stt_backends, stt_from_config, stt_providers, tts_backends,
    tts_from_config, tts_providers, voice_api_key, voice_key_env, voice_list_source,
    AuthRequirement, SttProvider, SttRequest, SttResult, TtsProvider, TtsRequest, TtsResult,
    VoiceBackendInfo, VoiceBackendKind, VoiceInfo, VoiceList, VoiceListSource,
};

/// After a retryable default failure at `failed_index`, the next fallback.
/// `None` failed_index starts the chain; `None` return exhausts it.
pub fn on_retryable_failure(
    policy: &ModelPolicy,
    failed_index: Option<usize>,
) -> Option<(usize, &DefaultModel)> {
    policy.fallbacks.next_after(failed_index)
}

/// Auxiliary for a scoped *model* capability (embeddings, rerank, vision...).
/// Services like STT/TTS are provider-plane, not model policy.
pub fn auxiliary<'a>(policy: &'a ModelPolicy, kind: &AuxiliaryKind) -> Option<&'a AuxiliaryModel> {
    policy.auxiliary(kind)
}

pub use pantheon_api::model::ModelPolicy as Policy;
