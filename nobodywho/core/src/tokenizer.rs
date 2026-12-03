use std::path::Path;
use std::sync::Arc;
use std::{ffi::CString, sync::Mutex};

use ahash::AHasher;
use llama_cpp_2::{
    model::LlamaModel,
    mtmd::{
        MtmdBitmap, MtmdContext, MtmdContextParams, MtmdInputChunkType, MtmdInputChunks,
        MtmdInputText,
    },
    token::LlamaToken,
};
use std::hash::{Hash, Hasher};
use tracing::{info, warn};

use crate::content::{ContentPart, MessageContent};
use crate::{errors::MultimodalError, errors::TokenizationError};

/// A prompt is just message content that has not been attached to a message
/// yet — the same interleaving of text and media, with the same flattening to
/// mtmd markers.
pub type Prompt = MessageContent;
pub type PromptPart = ContentPart;

pub trait Promptable {
    fn to_prompt(&self) -> Prompt;
}

impl Promptable for String {
    fn to_prompt(&self) -> Prompt {
        Prompt::text(self.clone())
    }
}

impl Promptable for Prompt {
    fn to_prompt(&self) -> Prompt {
        self.clone()
    }
}

impl Promptable for &str {
    fn to_prompt(&self) -> Prompt {
        Prompt::text(*self)
    }
}

pub type ChunkId = String;

#[derive(Clone, Debug)]
pub enum TokenizerChunk {
    Text(Vec<LlamaToken>, ChunkId),
    Image(Arc<MtmdInputChunks>, ChunkId),
    Audio(Arc<MtmdInputChunks>, ChunkId),
}

impl TokenizerChunk {
    pub fn new_text(tokens: Vec<LlamaToken>) -> Self {
        let mut hasher = AHasher::default();
        tokens.hash(&mut hasher);
        let id = hasher.finish().to_string();
        Self::Text(tokens, id)
    }

    pub fn new_image(chunks: MtmdInputChunks) -> Self {
        let id = (0..chunks.len()).find_map(|i| {
            chunks
                .get(i)
                .filter(|c| c.chunk_type() == MtmdInputChunkType::Image)
                .map(|c| c.id().unwrap_or_default())
        });

        // We use unwrap or default here, as everything should always exist
        // & returning Result here would be the opposite of ergonomical
        Self::Image(Arc::new(chunks), id.unwrap_or_default())
    }

    pub fn new_audio(chunks: MtmdInputChunks) -> Self {
        let id = (0..chunks.len()).find_map(|i| {
            chunks
                .get(i)
                .filter(|c| c.chunk_type() == MtmdInputChunkType::Audio)
                .map(|c| c.id().unwrap_or_default())
        });

        Self::Audio(Arc::new(chunks), id.unwrap_or_default())
    }

    /// KV positions the chunk takes; fewer than its tokens for M-RoPE media.
    pub fn n_positions(&self) -> usize {
        match self {
            TokenizerChunk::Text(tokens, _) => tokens.len(),
            TokenizerChunk::Image(chunks_rc, _) | TokenizerChunk::Audio(chunks_rc, _) => (0
                ..chunks_rc.len())
                .map(|i| {
                    chunks_rc
                        .get(i)
                        .map(|c| c.n_positions() as usize)
                        .unwrap_or(0)
                })
                .sum(),
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Text(_, id) | Self::Image(_, id) | Self::Audio(_, id) => id,
        }
    }

    pub fn n_tokens(&self) -> usize {
        match self {
            TokenizerChunk::Text(tokens, _) => tokens.len(),
            TokenizerChunk::Image(chunks_rc, _) | TokenizerChunk::Audio(chunks_rc, _) => (0
                ..chunks_rc.len())
                .map(|i| chunks_rc.get(i).map(|c| c.n_tokens()).unwrap_or(0))
                .sum(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct TokenizerChunks {
    chunks: Vec<TokenizerChunk>,
}

impl Default for TokenizerChunks {
    fn default() -> Self {
        Self::new()
    }
}

impl std::iter::IntoIterator for TokenizerChunks {
    type Item = TokenizerChunk;
    type IntoIter = std::vec::IntoIter<TokenizerChunk>;
    fn into_iter(self) -> Self::IntoIter {
        self.chunks.into_iter()
    }
}

impl TokenizerChunks {
    pub fn n_tokens(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.n_tokens()).sum()
    }

    pub fn n_positions(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.n_positions()).sum()
    }

    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    /// `(tokens, positions)` kept by a cut at `n_tokens`; a cut inside media moves back to its start.
    pub fn cut_at(&self, n_tokens: usize) -> (usize, usize) {
        let mut tokens = 0;
        let mut positions = 0;
        for chunk in &self.chunks {
            if tokens + chunk.n_tokens() > n_tokens {
                return match chunk {
                    TokenizerChunk::Text(..) => (n_tokens, positions + (n_tokens - tokens)),
                    TokenizerChunk::Image(..) | TokenizerChunk::Audio(..) => (tokens, positions),
                };
            }
            tokens += chunk.n_tokens();
            positions += chunk.n_positions();
        }
        (tokens, positions)
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub fn new() -> Self {
        Self { chunks: vec![] }
    }

    pub fn iter(&self) -> impl Iterator<Item = &TokenizerChunk> {
        self.chunks.iter()
    }

    pub fn get(&self, index: usize) -> Option<&TokenizerChunk> {
        self.chunks.get(index)
    }

    pub fn list_ids(&self) -> Vec<&str> {
        self.chunks.iter().map(|chunk| chunk.id()).collect()
    }

    pub fn append(&mut self, other: TokenizerChunk) -> &mut Self {
        let next = match (self.chunks.pop(), other) {
            (Some(TokenizerChunk::Text(tokens, _)), TokenizerChunk::Text(other_tokens, _)) => {
                let tokens = tokens.into_iter().chain(other_tokens).collect::<Vec<_>>();

                TokenizerChunk::new_text(tokens)
            }
            (Some(last), other) => {
                self.chunks.push(last);
                other
            }
            (_, other) => other,
        };

        self.chunks.push(next);
        self
    }

    /// Returns [start, end) position of the chunk at the given index.
    pub fn chunk_bounds(&self, index: usize) -> (usize, usize) {
        let mut start = 0;
        let mut i = 0;

        while i < index {
            start += self.chunks[i].n_tokens();
            i += 1;
        }

        let end = start + self.chunks[i].n_tokens();
        (start, end)
    }

    pub fn to_token_ids(&self) -> Vec<Option<i32>> {
        self.chunks
            .iter()
            .flat_map(|chunk| -> Vec<Option<i32>> {
                match chunk {
                    TokenizerChunk::Text(tokens, _) => tokens.iter().map(|t| Some(t.0)).collect(),
                    TokenizerChunk::Image(_, _) | TokenizerChunk::Audio(_, _) => {
                        vec![None; chunk.n_tokens()]
                    }
                }
            })
            .collect()
    }

    pub fn tail(&self, from_pos: usize) -> TokenizerChunks {
        if from_pos >= self.n_tokens() {
            return TokenizerChunks::new();
        }

        // Find the chunk that contains from_pos
        let mut pos = 0;
        let mut i = 0;
        while i < self.chunks.len() {
            let chunk_size = self.chunks[i].n_tokens();
            if pos + chunk_size > from_pos {
                // from_pos is within this chunk
                break;
            }
            pos += chunk_size;
            i += 1;
        }

        // Calculate offset within the current chunk
        let offset_in_chunk = from_pos - pos;

        match &self.chunks[i] {
            TokenizerChunk::Text(tokens, _) => {
                let (_, tail_tokens) = tokens.split_at(offset_in_chunk);
                let mut new_chunks = vec![TokenizerChunk::new_text(tail_tokens.to_vec())];
                new_chunks.extend_from_slice(&self.chunks[i + 1..]);

                TokenizerChunks { chunks: new_chunks }
            }
            TokenizerChunk::Image(_chunks, _) | TokenizerChunk::Audio(_chunks, _) => {
                TokenizerChunks {
                    chunks: self.chunks[i..].to_vec(),
                }
            }
        }
    }

    /// Keep only the first `n_tokens` positions; the inverse of [`Self::tail`].
    /// A media chunk is never split, so the cut must not fall inside one.
    pub fn truncate(&mut self, n_tokens: usize) {
        if n_tokens >= self.n_tokens() {
            return;
        }

        let mut pos = 0;
        let mut keep = 0;
        while pos + self.chunks[keep].n_tokens() <= n_tokens {
            pos += self.chunks[keep].n_tokens();
            keep += 1;
        }

        let rest = n_tokens - pos;
        if rest > 0 {
            match &self.chunks[keep] {
                TokenizerChunk::Text(tokens, _) => {
                    self.chunks[keep] = TokenizerChunk::new_text(tokens[..rest].to_vec());
                    keep += 1;
                }
                TokenizerChunk::Image(..) | TokenizerChunk::Audio(..) => {
                    debug_assert!(false, "cannot truncate inside a media chunk");
                }
            }
        }
        self.chunks.truncate(keep);
    }
}

pub fn find_chunks_prefix_difference(old: &TokenizerChunks, new: &TokenizerChunks) -> usize {
    let longest_common_chunk_prefix_index = new
        .iter()
        .zip(old.iter())
        .position(|(a, b)| a.id() != b.id());

    // common prefix found, we just need to find if the new is longer or shorter than the old
    let Some(chunk_prefix_index) = longest_common_chunk_prefix_index else {
        if old.len() >= new.len() {
            return new.n_tokens();
        } else {
            return old.n_tokens();
        }
    };

    let (new_start, _) = new.chunk_bounds(chunk_prefix_index);

    // text and text are colliding, we are going into the tokens
    if let (Some(TokenizerChunk::Text(new_tokens, _)), Some(TokenizerChunk::Text(old_tokens, _))) =
        (new.get(chunk_prefix_index), old.get(chunk_prefix_index))
    {
        // Length of the shared token prefix within this chunk.
        let shared_tokens = new_tokens
            .iter()
            .zip(old_tokens.iter())
            .take_while(|(a, b)| a == b)
            .count();
        return new_start + shared_tokens;
    }

    // image/audio and image/audio, or image/audio and text are colliding
    new_start
}

// Here, the model is represented implicitly by the MTMD context
#[derive(Debug)]
pub struct ProjectionModel {
    pub ctx: MtmdContext, // TODO: Make models abstraction layer (projection model, main model, etc.) and force encapsulation
}

impl ProjectionModel {
    pub fn from_path(
        path: &std::path::Path,
        parent_model: &LlamaModel,
        use_gpu: bool,
    ) -> Result<Self, MultimodalError> {
        // The projection model is built during model load, before any chat exists, so it
        // always uses the detected count rather than a per-chat request.
        let n_threads = crate::cpu::inference_thread_count(None) as i32;

        let media_marker = llama_cpp_2::mtmd::mtmd_default_marker().to_string();

        let mtmd_params = MtmdContextParams {
            use_gpu,
            print_timings: false,
            n_threads,
            media_marker: CString::new(media_marker.to_string())
                .expect("Failed to create CString for marker"),
            image_min_tokens: -1, // -1 means 'use model default'
            image_max_tokens: -1, // -1 means 'use model default'
        };

        match MtmdContext::init_from_file(&path.to_string_lossy(), parent_model, &mtmd_params) {
            Ok(ctx) => {
                info!("MTMD context initialized successfully");
                Ok(Self { ctx })
            }
            Err(e) => {
                warn!(error = %e, "Failed to initialize MTMD context:");

                Err(MultimodalError::ContextNotInitialized)
            }
        }
    }

    pub fn tokenize(&self, bitmap: &MtmdBitmap) -> Result<TokenizerChunk, TokenizationError> {
        let media_marker = llama_cpp_2::mtmd::mtmd_default_marker().to_string();
        let mtmd_chunks = self
            .ctx
            .tokenize(
                MtmdInputText {
                    text: media_marker,
                    add_special: false,
                    parse_special: true,
                },
                &[bitmap],
            )
            .map_err(|e| TokenizationError::ProjectionTokenizationError(e.to_string()))?;

        if bitmap.is_audio() {
            Ok(TokenizerChunk::new_audio(mtmd_chunks))
        } else {
            Ok(TokenizerChunk::new_image(mtmd_chunks))
        }
    }

    pub fn load_image(&self, path: &Path) -> Result<MtmdBitmap, MultimodalError> {
        let p = path.to_string_lossy().into_owned();
        let bitmap = MtmdBitmap::from_file(&self.ctx, p.as_str(), false).map_err(|e| {
            MultimodalError::LoadImage {
                path: p.clone(),
                error: e.to_string(),
            }
        })?;

        info!(path = %p, "Loading image for MTMD");

        Ok(bitmap)
    }

    pub fn load_audio(&self, path: &Path) -> Result<MtmdBitmap, MultimodalError> {
        let p = path.to_string_lossy().into_owned();
        let bitmap = MtmdBitmap::from_file(&self.ctx, p.as_str(), false).map_err(|e| {
            MultimodalError::LoadAudio {
                path: p.clone(),
                error: e.to_string(),
            }
        })?;

        info!(path = %p, "Loading audio for MTMD");

        Ok(bitmap)
    }
}

#[derive(Debug)]
pub struct Tokenizer<'a> {
    model: &'a LlamaModel,
    projection_model: Option<&'a Mutex<ProjectionModel>>,
}

impl<'a> Tokenizer<'a> {
    pub fn new(
        model: &'a LlamaModel,
        projection_model: Option<&'a Mutex<ProjectionModel>>,
    ) -> Self {
        Self {
            projection_model,
            model,
        }
    }

    pub fn tokenize(
        &self,
        rendered_chat: String,
        bitmaps: Vec<&MtmdBitmap>,
    ) -> Result<TokenizerChunks, TokenizationError> {
        let text_chunks = self.tokenize_text(&rendered_chat);

        let n_image_markers = text_chunks.len() - 1;
        if n_image_markers != bitmaps.len() {
            let preview = rendered_chat.chars().take(200).collect::<String>();
            return Err(TokenizationError::MediaMarkerMismatch {
                n_markers: n_image_markers,
                n_bitmaps: bitmaps.len(),
                template_preview: preview,
            });
        }

        let image_chunks = if !bitmaps.is_empty() {
            self.tokenize_media(bitmaps)?
        } else {
            vec![]
        };
        let chunks = self
            .interleave(text_chunks, image_chunks)
            .into_iter()
            .filter(|chunk| chunk.n_tokens() > 0)
            .collect();

        Ok(TokenizerChunks { chunks })
    }

    fn tokenize_text(&self, text: &str) -> Vec<TokenizerChunk> {
        let media_marker = llama_cpp_2::mtmd::mtmd_default_marker().to_string();
        text.split(media_marker.as_str())
            .enumerate()
            .map(|(idx, split)| {
                let vocab = self.model.vocab();
                let tokens = vocab.tokenize(
                    split.as_bytes(),
                    // Add a BOS token to the first chunk.
                    // FIXME(madsmtm): This seems brittle, we should possibly
                    // add the token ourselves?
                    idx == 0,
                    true,
                );
                // Templates that render `bos_token` themselves (e.g. Gemma) would get a second one.
                let bos = vocab.bos();
                let doubled = tokens.len() >= 2 && tokens[0] == bos && tokens[1] == bos;
                TokenizerChunk::new_text(if doubled {
                    tokens[1..].to_vec()
                } else {
                    tokens
                })
            })
            .collect::<Vec<TokenizerChunk>>()
    }

    fn tokenize_media(
        &self,
        bitmaps: Vec<&MtmdBitmap>,
    ) -> Result<Vec<TokenizerChunk>, TokenizationError> {
        let projection_model = self.projection_model.as_ref().ok_or(
            TokenizationError::ProjectionTokenizationError("Context not initialized".to_string()),
        )?;

        // Tokenize each media item separately to get individual chunks
        bitmaps
            .iter()
            .map(|bitmap| projection_model.lock().unwrap().tokenize(bitmap))
            .collect::<Result<Vec<_>, TokenizationError>>()
    }

    fn interleave<T>(&self, v1: Vec<T>, v2: Vec<T>) -> Vec<T> {
        let mut ai = v1.into_iter();
        let mut bi = v2.into_iter();
        let mut out = Vec::new();

        loop {
            match (ai.next(), bi.next()) {
                (Some(x), Some(y)) => {
                    out.push(x);
                    out.push(y);
                }
                (Some(x), None) => {
                    out.push(x);
                    out.extend(ai);
                    break;
                }
                (None, Some(y)) => {
                    out.push(y);
                    out.extend(bi);
                    break;
                }
                (None, None) => break,
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use llama_cpp_2::mtmd::MtmdInputChunks;

    /// Templates that render the BOS token themselves (e.g. Gemma) must not get a second one.
    #[test]
    fn test_single_bos_when_template_renders_it() {
        let Some(model) = crate::test_utils::load_model_from_env("TEST_VISION_MODEL", None) else {
            return;
        };
        let vocab = model.language_model.vocab();
        let bos = vocab.bos();
        let piece = vocab.token_to_piece(bos, true, None);
        let rendered = format!("{}hello", String::from_utf8_lossy(&piece));
        let chunks = Tokenizer::new(&model.language_model, None)
            .tokenize(rendered, vec![])
            .unwrap();
        let Some(TokenizerChunk::Text(tokens, _)) = chunks.iter().next() else {
            panic!("expected a text chunk");
        };
        assert_eq!(tokens[0], bos);
        assert_ne!(tokens[1], bos);
    }

    // Test helper functions to create chunks without needing full model/MTMD context

    /// Creates a text chunk with the given token IDs
    fn create_text_chunk(tokens: Vec<i32>) -> TokenizerChunk {
        let llama_tokens: Vec<LlamaToken> = tokens.into_iter().map(LlamaToken::new).collect();
        TokenizerChunk::new_text(llama_tokens)
    }

    /// Creates TokenizerChunks from a vector of chunks
    fn create_chunks(chunks: Vec<TokenizerChunk>) -> TokenizerChunks {
        TokenizerChunks { chunks }
    }

    /// Creates a mock image chunk with a given ID
    /// Since we can't easily create real MtmdInputChunks without a model,
    /// we'll use the internal constructor directly for testing
    fn create_image_chunk(id: &str) -> TokenizerChunk {
        // Create an empty MtmdInputChunks as a placeholder
        let chunks = MtmdInputChunks::new();
        // Manually construct with an ID for testing purposes
        TokenizerChunk::Image(Arc::new(chunks), id.to_string())
    }

    // ===== A. Text-Only Tests =====

    #[test]
    fn test_text_only_identical() {
        // Old: ["Hello", " world"]
        // New: ["Hello", " world"]
        // Expected: prefix_index = total tokens, tail = empty
        let old = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]), // "Hello"
            create_text_chunk(vec![4, 5, 6]), // " world"
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]), // "Hello"
            create_text_chunk(vec![4, 5, 6]), // " world"
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 6); // All 6 tokens match
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Nothing to reload
    }

    #[test]
    fn test_text_only_new_longer() {
        // Old: ["Hello"]
        // New: ["Hello", " world"]
        // Expected: prefix_index = tokens in "Hello", tail = tokens in " world"
        let old = create_chunks(vec![create_text_chunk(vec![1, 2, 3])]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]), // "Hello"
            create_text_chunk(vec![4, 5, 6]), // " world"
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // First 3 tokens match
        assert_eq!(new.tail(prefix_index).n_tokens(), 3); // Need to load " world"
    }

    #[test]
    fn test_text_only_new_shorter() {
        // Old: ["Hello", " world"]
        // New: ["Hello"]
        // Expected: prefix_index = tokens in "Hello", tail = empty
        let old = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]), // "Hello"
            create_text_chunk(vec![4, 5, 6]), // " world"
        ]);
        let new = create_chunks(vec![create_text_chunk(vec![1, 2, 3])]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // First 3 tokens match
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Nothing to reload
    }

    #[test]
    fn test_text_only_partial_overlap_in_chunk() {
        // Old: ["Hello world"] (single chunk, tokens [1,2,3,4,5])
        // New: ["Hello there"] (single chunk, tokens [1,2,3,6,7])
        // Expected: prefix_index = tokens in "Hello ", tail = tokens in "there"
        // Tests token-level diffing within a text chunk
        let old = create_chunks(vec![create_text_chunk(vec![1, 2, 3, 4, 5])]);
        let new = create_chunks(vec![create_text_chunk(vec![1, 2, 3, 6, 7])]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // First 3 tokens match
        assert_eq!(new.tail(prefix_index).n_tokens(), 2); // Need to load tokens [6, 7]
    }

    #[test]
    fn test_text_only_no_overlap() {
        // Old: ["Hello"]
        // New: ["Goodbye"]
        // Expected: prefix_index = 0, tail = all new tokens
        let old = create_chunks(vec![create_text_chunk(vec![1, 2, 3])]);
        let new = create_chunks(vec![create_text_chunk(vec![4, 5, 6])]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // No common prefix
        assert_eq!(new.tail(prefix_index).n_tokens(), 3); // All new tokens
    }

    #[test]
    fn test_text_only_empty_old() {
        // Old: [] (empty)
        // New: ["Hello"]
        // Expected: prefix_index = 0, tail = all new tokens
        let old = create_chunks(vec![]);
        let new = create_chunks(vec![create_text_chunk(vec![1, 2, 3])]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // No common prefix
        assert_eq!(new.tail(prefix_index).n_tokens(), 3); // All new tokens
    }

    #[test]
    fn test_text_only_empty_new() {
        // Old: ["Hello"]
        // New: [] (empty)
        // Expected: prefix_index = 0, tail = empty
        let old = create_chunks(vec![create_text_chunk(vec![1, 2, 3])]);
        let new = create_chunks(vec![]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // No common prefix
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Nothing to reload
    }

    #[test]
    fn test_text_only_single_chunk_old_is_prefix_of_new() {
        // Old: one chunk [1,2,3]; New: one chunk [1,2,3,4,5] (appended a turn).
        // The whole prompt is a single Text chunk, so old's tokens are a prefix
        // of new's. The chunk ids differ (different content), so this exercises
        // the token-level compare where `position` finds no divergence.
        // Regression: this used to return 0, discarding the whole KV cache.
        let old = create_chunks(vec![create_text_chunk(vec![1, 2, 3])]);
        let new = create_chunks(vec![create_text_chunk(vec![1, 2, 3, 4, 5])]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // First 3 tokens are already cached
        assert_eq!(new.tail(prefix_index).n_tokens(), 2); // Only [4, 5] need loading
    }

    #[test]
    fn test_text_only_single_chunk_new_is_prefix_of_old() {
        // Old: one chunk [1,2,3,4,5]; New: one chunk [1,2,3] (context shrank).
        // New's tokens are a prefix of old's; the entire new render is cached.
        let old = create_chunks(vec![create_text_chunk(vec![1, 2, 3, 4, 5])]);
        let new = create_chunks(vec![create_text_chunk(vec![1, 2, 3])]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // All of new is already cached
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Nothing to reload
    }

    #[test]
    fn test_text_only_multiple_chunks_differ_at_boundary() {
        // Old: ["Hello", " ", "world"]
        // New: ["Hello", " ", "there"]
        // Expected: Differs at chunk 2, returns appropriate prefix_index and tail
        let old = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),    // "Hello"
            create_text_chunk(vec![4]),          // " "
            create_text_chunk(vec![5, 6, 7, 8]), // "world"
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),   // "Hello"
            create_text_chunk(vec![4]),         // " "
            create_text_chunk(vec![9, 10, 11]), // "there"
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 4); // "Hello" (3) + " " (1) = 4 tokens match
        assert_eq!(new.tail(prefix_index).n_tokens(), 3); // Need to load "there"
    }

    // ===== B. Image Tests =====

    #[test]
    fn test_image_only_identical() {
        // Old: [Image(chunks_a)] (same image ID)
        // New: [Image(chunks_a)] (same image ID)
        // Expected: prefix_index = image token count, tail = empty
        let old = create_chunks(vec![create_image_chunk("image_1")]);
        let new = create_chunks(vec![create_image_chunk("image_1")]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // Images match (0 tokens in empty MtmdInputChunks)
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Nothing to reload
    }

    #[test]
    fn test_image_only_collision() {
        // Old: [Image(chunks_a)]
        // New: [Image(chunks_b)] (different image ID)
        // Expected: prefix_index = 0 (start of first chunk), tail = Image(chunks_b) entirely
        // Validates that image collisions cause full image reload
        let old = create_chunks(vec![create_image_chunk("image_1")]);
        let new = create_chunks(vec![create_image_chunk("image_2")]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // Images differ, restart from beginning
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Empty MtmdInputChunks has 0 tokens
    }

    #[test]
    fn test_image_new_longer() {
        // Old: [Image(img1)]
        // New: [Image(img1), Image(img2)]
        // Expected: prefix_index = tokens in img1, tail = Image(img2)
        let old = create_chunks(vec![create_image_chunk("image_1")]);
        let new = create_chunks(vec![
            create_image_chunk("image_1"),
            create_image_chunk("image_2"),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // img1 matches (0 tokens)
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // img2 to load (0 tokens in empty chunk)
    }

    #[test]
    fn test_image_new_shorter() {
        // Old: [Image(img1), Image(img2)]
        // New: [Image(img1)]
        // Expected: prefix_index = tokens in img1, tail = empty
        let old = create_chunks(vec![
            create_image_chunk("image_1"),
            create_image_chunk("image_2"),
        ]);
        let new = create_chunks(vec![create_image_chunk("image_1")]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // img1 matches (0 tokens)
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Nothing to reload
    }

    // ===== C. Mixed Text and Image Tests =====

    #[test]
    fn test_mixed_text_then_image_identical() {
        // Old: [Text("Hello"), Image(img1)]
        // New: [Text("Hello"), Image(img1)]
        // Expected: prefix_index = total tokens, tail = empty
        let old = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_image_chunk("image_1"),
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_image_chunk("image_1"),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // All tokens match
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Nothing to reload
    }

    #[test]
    fn test_mixed_text_then_image_image_collision() {
        // Old: [Text("Hello"), Image(img1)]
        // New: [Text("Hello"), Image(img2)]
        // Expected: prefix_index = tokens in "Hello", tail = Image(img2)
        // Validates that text prefix is preserved, but image is reloaded
        let old = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_image_chunk("image_1"),
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_image_chunk("image_2"),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // Text matches
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Image to reload (0 tokens in empty chunk)
    }

    #[test]
    fn test_mixed_text_collision_before_image() {
        // Old: [Text("Hello"), Image(img1)]
        // New: [Text("Goodbye"), Image(img1)]
        // Expected: prefix_index = 0, tail = entire new chunks
        // Text differs first, so everything reloads
        let old = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_image_chunk("image_1"),
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![4, 5, 6]),
            create_image_chunk("image_1"),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // Text differs immediately
        assert_eq!(new.tail(prefix_index).n_tokens(), 3); // All new tokens (text only, image has 0)
    }

    #[test]
    fn test_mixed_text_partial_collision_before_image() {
        // Old: [Text("Hello world"), Image(img1)]
        // New: [Text("Hello there"), Image(img1)]
        // Expected: prefix_index = tokens in "Hello ", tail = tokens in "there" + Image(img1)
        // Token-level diffing in text chunk, then image reloaded
        let old = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3, 4, 5]), // "Hello world"
            create_image_chunk("image_1"),
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3, 6, 7]), // "Hello there"
            create_image_chunk("image_1"),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // First 3 tokens match
        assert_eq!(new.tail(prefix_index).n_tokens(), 2); // tokens [6, 7] (image part gets cut off in tail)
    }

    #[test]
    fn test_mixed_image_then_text_identical() {
        // Old: [Image(img1), Text("Hello")]
        // New: [Image(img1), Text("Hello")]
        // Expected: prefix_index = total tokens, tail = empty
        let old = create_chunks(vec![
            create_image_chunk("image_1"),
            create_text_chunk(vec![1, 2, 3]),
        ]);
        let new = create_chunks(vec![
            create_image_chunk("image_1"),
            create_text_chunk(vec![1, 2, 3]),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // All tokens match (0 from image + 3 from text)
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Nothing to reload
    }

    #[test]
    fn test_mixed_image_then_text_text_differs() {
        // Old: [Image(img1), Text("Hello")]
        // New: [Image(img1), Text("Goodbye")]
        // Expected: prefix_index = tokens in img1, tail = Text("Goodbye")
        let old = create_chunks(vec![
            create_image_chunk("image_1"),
            create_text_chunk(vec![1, 2, 3]),
        ]);
        let new = create_chunks(vec![
            create_image_chunk("image_1"),
            create_text_chunk(vec![4, 5, 6]),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // Image matches (0 tokens)
        assert_eq!(new.tail(prefix_index).n_tokens(), 3); // New text tokens
    }

    #[test]
    fn test_mixed_complex_interleaving() {
        // Old: [Text("A"), Image(img1), Text("B"), Image(img2)]
        // New: [Text("A"), Image(img1), Text("B"), Image(img3)]
        // Expected: Differs at img2 vs img3, appropriate prefix and tail
        let old = create_chunks(vec![
            create_text_chunk(vec![1]),
            create_image_chunk("image_1"),
            create_text_chunk(vec![2]),
            create_image_chunk("image_2"),
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1]),
            create_image_chunk("image_1"),
            create_text_chunk(vec![2]),
            create_image_chunk("image_3"),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 2); // Text("A") + Image(img1) + Text("B") = 2 tokens
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Image(img3) to reload (0 tokens)
    }

    #[test]
    fn test_mixed_text_to_image_collision() {
        // Old: [Text("Hello"), Text("world")]
        // New: [Text("Hello"), Image(img1)]
        // Expected: Chunks differ at position 1 (Text vs Image), returns appropriate result
        // Type collision between Text and Image chunks
        let old = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_text_chunk(vec![4, 5, 6]),
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_image_chunk("image_1"),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 3); // First text chunk matches
        assert_eq!(new.tail(prefix_index).n_tokens(), 0); // Image to reload (0 tokens)
    }

    #[test]
    fn test_mixed_image_to_text_collision() {
        // Old: [Image(img1), Text("world")]
        // New: [Text("Hello"), Text("world")]
        // Expected: Chunks differ at position 0, full reload
        let old = create_chunks(vec![
            create_image_chunk("image_1"),
            create_text_chunk(vec![4, 5, 6]),
        ]);
        let new = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_text_chunk(vec![4, 5, 6]),
        ]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0); // Type collision at position 0
        assert_eq!(new.tail(prefix_index).n_tokens(), 6); // All new tokens
    }

    // ===== D. Edge Cases =====

    #[test]
    fn test_empty_both() {
        // Old: []
        // New: []
        // Expected: prefix_index = 0, tail = empty
        let old = create_chunks(vec![]);
        let new = create_chunks(vec![]);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 0);
        assert_eq!(new.tail(prefix_index).n_tokens(), 0);
    }

    #[test]
    fn test_very_long_common_prefix() {
        // Old: 100 text chunks followed by one different chunk
        // New: Same 100 text chunks followed by a different chunk
        // Expected: Validates efficiency with long common prefixes
        let mut old_chunks = Vec::new();
        let mut new_chunks = Vec::new();

        // Create 100 identical chunks
        for i in 0..100 {
            old_chunks.push(create_text_chunk(vec![i, i + 1, i + 2]));
            new_chunks.push(create_text_chunk(vec![i, i + 1, i + 2]));
        }

        // Add different final chunks
        old_chunks.push(create_text_chunk(vec![1000, 1001]));
        new_chunks.push(create_text_chunk(vec![2000, 2001]));

        let old = create_chunks(old_chunks);
        let new = create_chunks(new_chunks);

        let prefix_index = find_chunks_prefix_difference(&old, &new);

        assert_eq!(prefix_index, 300); // 100 chunks * 3 tokens each
        assert_eq!(new.tail(prefix_index).n_tokens(), 2); // Final different chunk
    }

    // ===== E. KV Mirror Tests =====

    #[test]
    fn test_mirror_keeps_previous_reply_across_turns() {
        // The engine's mirror: sync each render's tail, then append the generated reply.
        // Text chunks merge on append, so each turn re-reads only the new tokens.
        let mut mirror = TokenizerChunks::new();
        let turns = [(0..10, 10..12), (0..23, 23..25), (0..34, 34..36)];
        let mut prev_len = 0;
        for (render, reply) in turns {
            let target = create_chunks(vec![create_text_chunk(render.clone().collect())]);
            let cut = find_chunks_prefix_difference(&mirror, &target);
            assert_eq!(cut, prev_len, "previous render and reply should be kept");

            mirror.truncate(cut);
            for chunk in target.tail(cut).iter() {
                mirror.append(chunk.clone());
            }
            mirror.append(create_text_chunk(reply.clone().collect()));
            prev_len = reply.end as usize;
        }
    }

    #[test]
    fn test_cut_at_keeps_text_cuts() {
        let chunks = create_chunks(vec![
            create_text_chunk(vec![1, 2, 3]),
            create_image_chunk("img"),
            create_text_chunk(vec![4, 5]),
        ]);

        for n in 0..=5 {
            assert_eq!(chunks.cut_at(n), (n, n));
        }
        assert_eq!(chunks.cut_at(10), (5, 5));
    }
}
