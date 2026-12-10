# Changelog

Notable user-facing changes to NobodyWho.

We follow [Semantic Versioning](https://semver.org/) for published bindings, which are released independently. Release entries list the package versions that contain the change.

Format is based on [Keep a Changelog 1.1.0](https://keepachangelog.com/en/1.1.0/), but we keep unreleased changes in individual files in [`.changeset/`](.changeset/) rather than editing them into this file directly. See [CONTRIBUTING.md](CONTRIBUTING.md#changelog-entries) for details.

## [Python v6.0.0, Flutter v7.0.0, Godot v14.0.0, Kotlin v7.0.0, React Native v7.0.0, Swift v7.0.0] - 2026-12-10

### Added

- The Kokoro text-to-speech backend and its `espeak-ng` dependency (GPL-3.0-or-later) are now behind the `kokoro` Cargo feature. It stays on by default, so prebuilt packages are unchanged. Build from source with `--no-default-features` to leave Kokoro and `espeak-ng` out.
- **React Native:** Added Web, Node.js (not yet on Windows) and Expo Web support by using WebAssembly. This is still experimental, and WebGPU is not supported so it can be fairly slow, but it should be usable for demos and unit tests.
- Updated `llama.cpp` to v1.1.1, adding support for Qwen4 (`qwen4exp`) models.

### Changed

- **Breaking:** `ask` and `complete` now prefill the context before returning the token stream, instead of prefilling when the stream is first read, so prefill errors are reported straight away. In most bindings the stream must now be awaited. See each binding's [release notes](https://github.com/nobodywho-ooo/nobodywho/releases) for how to migrate.
- **Python, Flutter, Kotlin, React Native and Swift:** Token streams now wait until you've consumed the previous token before constructing the next token, instead of running eagerly in a worker thread.

  This is important for backpressure and reliability (it avoids consuming resources producing tokens if nothing is consuming them), but if you're sometimes doing a lot of blocking work in your `for await stream` loop, then you might want to change that.
- **Breaking:** **Swift:** Changed `Encoder` and `CrossEncoder` constructors to be `async throws`, which allows communicating errors during construction.
- **Breaking:** **Flutter, Kotlin and React Native:** Moved `Encoder` and `CrossEncoder` constructors to be `.create` methods, which are `async` and allows communicating errors during construction.
- **Breaking:** **Python:** Moved `EncoderAsync` and `CrossEncoderAsync` constructors to be `.create` methods, which are `async` and allows communicating errors during construction.
- Hybrid and recurrent models such as Qwen3.5 and LFM2 now cache the system prompt specifically, so answers are faster after `reset_history()` or when the chat history is replaced with a new conversation, as long as the system prompt, tools and template variables are unchanged.
- Sliding-window-attention models such as Gemma 3 and Gemma 4 now use a windowed KV cache that only stores entries inside each layer's attention window, instead of a full-size cache. This greatly reduces memory use on long contexts (about 4.8 GB saved at 24k tokens for Gemma 4 26B).

  A windowed cache can only be cut inside the window. When a chat is edited further back than that, nobodywho re-reads from a checkpoint or from the start instead of reusing the cache, which can make that one turn slower. Multi-token-prediction speculative decoding uses the windowed cache too; embeddings keep the full cache.

### Fixed

- Kokoro text-to-speech reads text of any length. It used to fail with "Input is N phonemes; max 509" for anything over a few sentences; now it reads long text a piece at a time, splitting at sentence ends where it can, and returns one recording.
- **Kotlin:** Fixed a crash when initializing TextToSpeech on 64-bit ARM devices.
- **Python and Godot:** `Encoder` and `CrossEncoder` now wait for the context to be created and raise an error if that fails, instead of failing on first use.
- On Apple Silicon Macs, iPhones and iPads, `"auto"` model selection no longer counts the device's memory twice. It used to add the GPU's share of memory on top of the same RAM, so it could pick a model too big to leave room for anything else, such as Qwen3.6-27B instead of Gemma 4 12B on a 24 GB Mac.
- Chat prompts no longer start with two beginning-of-sequence (BOS) tokens for models whose chat template renders `bos_token` itself, such as Gemma. A doubled BOS could confuse these models and degrade output quality.
- Models with recurrent layers (Qwen3.5 and newer) or a sliding window (Gemma) no longer crash when a context leaves too little GPU memory for a checkpoint of the conversation. llama.cpp aborts the process when it can't allocate a checkpoint on the GPU, so the checkpoint is now kept in RAM instead when the GPU has no room for it.
- Nix builds on x86_64 now enable `avx2`, `f16c`, and `bmi2` for `llama.cpp` (matching the `x86-64-v3` baseline used in CI builds), instead of falling back to AVX1-only CPU kernels.
- Models that don't fit entirely in GPU memory now load. GPU offload used to fill all free VRAM with model weights, which left no room for the context, so a model slightly too big for the GPU (for example Gemma 4 12B on an 8 GB laptop GPU) failed with "Could not create context". Except on Android and the web, nobodywho now asks llama.cpp to fit the offload for a 4096-token context, leaving room for the KV cache and 512 MiB of VRAM free. Mixture-of-experts models such as Qwen3.6-35B-A3B keep their expert weights in RAM instead of moving whole layers there, which made them generate 1.4 to 2 times faster in our tests. Loading takes about a second longer for the fit.

## [Python v5.0.0, Flutter v6.0.0, Godot v13.0.0, Kotlin v6.0.0, React Native v6.0.0, Swift v6.0.0] - 2026-10-29

### Added

- Add support for Laya decision model inference, with choices, Boolean judgments, ordinal scores, and answer probabilities.
- Updated llama.cpp version from v0.5.0 (roughly) to v0.8.0.

  In particular, this adds support for GLM-5.3-Flash, EmbeddingGemma 2 and LiquidAI LFM3.

### Changed

- **Breaking:** Several changes to how tool calls are read from a model's output:

  - With tools, a chat now fails to start if the model's vocabulary doesn't have its format's tool call markers as single special tokens. All supported models have them.
  - A tool call cut off by stopping the generation or by the token limit is now kept as text and never runs. An LFM2 call could run before.
  - Qwen3.5, Qwen3.6 and FunctionGemma tool calls now pass an argument to the tool with the type its schema gives. Previously anything that parsed as JSON was converted, so a string parameter given `10` received the number `10` instead of `"10"`.
  - A tool call marker a model writes inside its reasoning is now part of the reasoning, and no longer starts a tool call.
  - A block of tool calls that can't be read is now streamed as text, not only returned in the response.
- ONNX Runtime, used for speech-to-text, text-to-speech and voice activity detection, is updated from 1.28 to 1.31.

### Fixed

- Conversation history as rendered to the LLM now matches exactly what the model saw and wrote. Previously some special tokens and whitespace could be added or lost. This can change output, but probably won't do so much.
- **Flutter:** No longer needs to download `onnxruntime.so` on Android x86_64, it is bundled with the rest of `libnobodywho_flutter.so`.
- A Hugging Face model path without a file name, such as `hf://owner/repo`, now fails with an error that shows the expected `hf://owner/repo/filename.gguf` format instead of a raw parser error.
- **React Native:** Added missing proguard-rules.pro, which should allow enabling R8 on Android.

## [Python v4.1.0, Flutter v5.1.0, Godot v12.1.0, Kotlin v5.1.0, React Native v5.1.0, Swift v5.1.0] - 2026-10-09

### Added

- Added support for the OpenCL and Vulkan backends on Android. This should give substantially higher performance on Android phones. Available for Flutter, Godot, Kotlin and React Native.
- Chats with recurrent and hybrid models, such as Qwen3.5, no longer re-read the whole conversation on most turns. The chat now saves the model state after each user message and rewinds to it, where it used to start over whenever an earlier answer was re-rendered differently, for example when thinking is dropped from the history.

  MTP speculative decoding now also works with recurrent and hybrid models, where it used to fail when a draft was rejected. For Qwen3.5, which keeps its MTP layers in the model file, pass the model file itself as the draft model; it is only loaded once.

  Available for all bindings.

### Fixed

- **Python:** `chat.completions.create()` and `responses.create()` no longer hang, and no longer occasionally return an empty answer. They hung on any answer of 32 tokens or more, and on shorter ones when Python logging was set to `INFO` or lower or when no other chat had answered in the process yet. With `stream=True`, chunks now arrive as they are generated, rather than all at once after the whole answer.
- Chats no longer leave stray tokens in the model's context after a reply. The chat assumed the model had read the whole rendered reply, including template text after the end-of-turn token that was never decoded, so later turns could land one token off and keep stale text in context (seen with Gemma 3). Affects all bindings.
- Qwen3.5 chats with an image no longer keep stale text in the model's context. The same applies to the older Qwen2-VL, Qwen2.5-VL and Qwen3-VL, and to PaddleOCR-VL. These models give an image fewer context positions than tokens, which the chat didn't account for, so after an image the old end of the conversation was never removed and new text was added after it. The context-full check and the reported context usage now also count all of an image's tokens. Affects all bindings.
- Speech-to-text no longer mixes up languages when one `SpeechToText` transcribes several files, or audio longer than 30 seconds. Language detection ran on whatever the previous transcription had left behind, so audio could be detected as, and transcribed in, the previous language. Affects all bindings.

## [Python v4.0.0, Flutter v5.0.0, Godot v12.0.0, Kotlin v5.0.0, React Native v5.0.0, Swift v5.0.0] - 2026-10-05

### Added

- Context shifting is configurable: how many turns to always keep at the start and end, the size to shrink to (a fraction of the context size or a number of tokens), or turning it off so a full context is an error. Pass `ContextShiftOptions` when creating a chat or later with `set_context_shift`. **Godot:** use the `"context_shift"` config key and `set_context_shift()` with a bool or Dictionary. Available for all bindings.
- Loaded models expose the identifier used to load them through a read-only `source` property. Available for all bindings.
- **Python:** Added OpenAI-compatible `chat.completions` and `responses` APIs with streaming, usage metadata, tool support, and request-level sampling.
- `SamplerBuilder` gained `constrain_with_json_schema`, `constrain_with_regex`, `constrain_with_grammar` and `json`, so a constraint can be combined with a temperature or a repetition penalty — the equivalent `SamplerPresets` each produce a finished sampler and cannot be layered. Available for all bindings.
- Support for the model scheme that [llama.app](https://llama.app) uses for its GGUF models which is `owner/repo:quantization`, where the repo name must end with `-GGUF`. Unlike llama.cpp, a quantization with no exact match in the repo is an error rather than a fallback to the repo's first model. Available for all bindings.

### Changed

- Context shifting now forgets the fewest turns needed to shrink the chat to half the context size. Previously it could forget up to twice as many. Affects all bindings.
- `SamplerPresets.dry()` now actually applies the DRY penalty. Its multiplier was 0.0, which llama.cpp reads as "disabled", so the preset was a no-op that sampled exactly like the default one. It is now 0.8, the value the preset's other numbers (base 1.75, allowed length 2) are tuned for. The preset leads with its DRY step, so the penalty sees the whole vocabulary rather than what survived truncation. Affects all bindings.
- **Breaking:** `SamplerConfig.from_json()` rejects a saved config with a grammar step inside `steps`, naming the step it could not read; move that entry into a `"grammar_steps"` list to load it. Affects Python, Flutter, Kotlin, React Native and Swift.
- **Breaking:** **Godot:** A complete reimplementation of every class exposed via the godot bindings (see docs for the new interfaces).
- `SamplerPresets.json()` and the new `SamplerBuilder.json()` now constrain with the JSON schema `{"type":"object"}` through llguidance, so they take the same faster per-token path as the other `constrain_with_*` presets. Output is still a JSON object of any shape, as the old grammar's root was an object too. The new grammar is slightly more permissive at the edges: the old one allowed at most one newline plus 20 spaces of indentation per gap, and could not emit exponents like `1e10`. Affects all bindings.
- `penalty_last_n` no longer accepts `-1`, use a positive value instead (good defaults are 64 for penalties sampling and 1024 for DRY sampling). Affects all bindings.
- **Breaking:** Every `SamplerPresets` entry now builds on the default sampler (top-k 20, top-p 0.95, temperature 0.6) and changes one thing, instead of producing a chain holding only its own step: enabling a constraint no longer drops the truncation and temperature you would otherwise be sampling with, and `top_k`, `top_p` and `temperature` each override their counterpart and leave the rest alone. Constrained output is valid as before but less random within the constrained set. `greedy` is unaffected — it needs no shift steps. Affects all bindings.
- **Breaking:** `SamplerConfig` holds its constraints in a new `grammar_steps` list instead of mixing them into `steps`, and `json_schema`, `regex` and `lark` are now grammar steps rather than shift steps. The chain runs the grammar steps, then the shift steps, then the sample step, so a grammar cannot end up behind a truncation step that leaves it nothing valid to pick. Shift steps run in the order you add them, which matters for `dry`, `penalties` and `logit_bias`: they only reshuffle a shortlist if you chain them after a truncation step. Note that llama.cpp's own default chain leads with the penalties. Affects all bindings.
- A system message is now allowed after the start of the chat history. It stays in the history, for the chat template to render in place. On a model without a system role, where the system prompt is folded into the first user message and only a leading one can be, generating reports an error saying where to move the instruction. Affects all bindings.

### Fixed

- **Breaking:** ONNX Runtime, used for speech-to-text, text-to-speech and voice activity detection, is updated from 1.24 to 1.28. CUDA acceleration now needs a driver that supports CUDA 13, as CUDA 12 builds are no longer shipped. On platforms without CUDA support, requesting the `cuda` device now fails with "CUDA is not supported on this platform". Affects all bindings.
- **Flutter:** Logs are now forwarded to Dart's `package:logging`. Configure it as described in their documentation.
- A FunctionGemma tool call whose argument value spans multiple lines is no longer dropped. The tool-call grammar lets a value contain newlines (a file body, a code snippet), but the extractor stopped at the first newline and discarded the whole call, so no tool ran. Multi-line values are now parsed. Affects all bindings.
- **Godot:** Tool functions may now be async.
- **Godot:** Tool functions now allow all scene manipulations (they are now called on the main thread).
- Kokoro speech synthesis no longer garbles contractions written with typographic apostrophes (`’`, `‘`, `´`, `` ` ``) or curly double quotes (`“ ”`), which word processors and phone autocorrect produce — `it’s` was spoken "it-ess", `don’t` "don-tee". They now fold to their ASCII counterparts before phonemization, as the supertonic backend already did. Affects all bindings.
- Fix logs from llama.cpp's multimodal backend not being sent to the platform's logging mechanism. Affects all bindings.
- **Python:** Pressing Ctrl+C during a synchronous GGUF model download now cancels the download, raises `KeyboardInterrupt`, and removes the incomplete temporary file.
- **React Native:** Type errors in `Chat.tokenize`. Changed `async tokenize(message: string | Prompt): Promise<(number | null)[]>` to `async tokenize(message: string | Prompt): Promise<(number | undefined)[]>`. The `null` type was incorrect, as the embedding slots are represented by `undefined` in the TypeScript binding.
- Speech-to-text works with the `fp16` and `q4f16` Whisper quantizations. Before, both failed while the model was loading. Affects all bindings.
- Text a model writes before a tool call is now kept in the chat history. Previously whatever a model generated (and streamed) before the tool call was forgotten and not visible in `get_chat_history()`. It is now stored as content in the assistant message and is rendered next to the tool call. Note that the tool call is still stored in history as the function name and its arguments. Affects all bindings.

### Removed

- **Breaking:** The deprecated `SamplerPresets.grammar()` preset and `SamplerBuilder.grammar()` step are gone, along with the `{"type": "grammar"}` entry in a serialized config. Both have been deprecated since June 2026 in favour of `constrain_with_grammar()`, which accepts the same GBNF as well as Lark and takes the faster llguidance path — switch to it and drop the `root` argument, which was always `"root"` in practice. The one thing it cannot express is a lazy grammar: `trigger_on`, which let the model write freely until a marker before the grammar took effect, has no llguidance equivalent and is removed with no replacement. Godot's method was `set_sampler_preset_grammar()`. Affects all bindings.
- **Breaking:** The `lark_with_slices` sampler step is gone. Nothing constructed it, so the only way to have one is a hand-written sampler config, and `SamplerConfig.from_json()` now rejects a payload containing `{"type": "lark_with_slices"}`. Change it to `{"type": "lark"}` to keep the same grammar. Affects Python, Flutter, Kotlin, React Native and Swift.

## [Python v3.0.0, Flutter v4.0.0, Godot v11.0.0, Kotlin v4.0.0, React Native v4.0.0, Swift v4.0.0] - 2026-09-09

### Added

- `Chat.complete(messages)` answers a whole conversation passed as a list of messages, for when you would rather hand over the conversation than let the `Chat` remember it. The list becomes the chat history and the response is appended, so `ask()` continues from there. A system message at the front sets the chat's system prompt; leave it out and the prompt already on the chat is kept. Media referenced by the messages is re-read from its file path, so a saved conversation containing images or audio can be replayed. Available for all bindings.
- Message content can now be a list of typed parts, interleaving text with images and audio in a single message — the shape the OpenAI and Anthropic libraries use, so a multimodal conversation can be handed to `complete()` directly. Parts are `text`, `image` and `audio`; a plain string stays valid wherever content is accepted. Available for all bindings.
- `complete()` now accepts the chat's other settings per call — the sampler, the template variables and the tools. They follow the same rule as the system message: what you pass stays set, what you leave out is kept, so specifying all of them makes the call independent of whatever the chat is currently holding. Applying them in the same call as the turn also makes it atomic, where a setter followed by `complete()` is two round-trips another caller can interleave with. Note that changing the tools re-selects the chat template, so that turn re-prefills from near token zero. Python and Flutter take these as named arguments; Kotlin, Swift and React Native take an `Options` object; Godot takes a `NobodyWhoChatOptions` through a separate `complete_with_options()`, and omits tools since Godot registers those on the chat node with `add_tool()`. Available for all bindings.

### Changed

- **Breaking:** a message's media is now part of its content instead of a separate `assets` list, and the `Asset` type is gone. Where you passed `{"role": "user", "content": "...", "assets": [...]}`, pass a content list of parts instead. The media file path now lives on the part it belongs to, so the ordering of text and media within a message is explicit rather than implied. Affects all bindings.
- **Breaking:** the system prompt is no longer stored as the first chat message; it is a setting on the `Chat`, as in the Anthropic and Gemini SDKs. `get_chat_history()` therefore never returns a system message, and `complete()` no longer clears the system prompt when the list you pass has none. Media in a system message is now rejected, since no chat template supports it. Affects all bindings.
- **Breaking:** `PromptPart` is now `ContentPart`, since one type now describes both a prompt and a message's content, and its text variant's field is `text` rather than `content`. Only Swift is affected: it re-exports the type directly, so `[PromptPart]` becomes `[ContentPart]` and `.text(content:)` becomes `.text(text:)`. Flutter, Kotlin and React Native build prompts through their own part types, which are unchanged.
- **Breaking:** the errors Flutter's chat setters throw are no longer `SetterError`; catch them as plain exceptions rather than by type. This covers `setChatHistory`, `setSamplerConfig`, `setTools`, `setSystemPrompt`, `setTemplateVariable(s)`, `resetContext` and `resetHistory`. `SetterError` was an opaque Dart class carrying no message, so the reason a setter failed could not be read; the exception now carries the rendered error text, as the generation methods already did. The history validation `setChatHistory` performs is the same on every binding — see the system prompt entry above.
- **Godot:** a chat setter the worker rejects now emits `worker_failed` alongside logging the error, the same way a dropped generation is reported. `set_sampler_preset_*` and `set_sampler_config` previously discarded the error entirely.
- **Breaking:** raw JSON content now round-trips through a `{"type": "raw", "value": …}` wrapper. `text`, `image` and `audio` are reserved tags: a content array whose entries all carry one of them is read as content parts, while a non-empty array carrying none of them reaches the chat template as a real list — which is what `from_json()` is for, on models finetuned on structured turns. Since both shapes are arrays of `type`-tagged objects, raw content that happens to look like parts would otherwise be read back as parts, so `get_chat_history()` returns it wrapped; the wrapper is accepted on the way in and stripped before the template sees it. Mixing part tags with other tags in one array, or using a reserved tag with fields that do not parse, is now an error instead of being passed through untouched. Affects all bindings.
- Handing `complete()` both a sampler and a set of tools no longer compiles the tool-calling grammar twice for that turn, and no longer redoes the ~400 ms llguidance initialisation — nor does changing the sampler alone. The tokenizer state a grammar is compiled against depends on the model rather than the grammar, so it is now built once per chat and reused, leaving only the grammar compile itself and turning hundreds of milliseconds of per-turn overhead into single-digit milliseconds. Available for all bindings.

### Fixed

- A rejected chat setter no longer kills the chat. `set_sampler_config`, `set_tools` and `reset_chat` used to end the worker, so the reason was only logged and every later call — including `ask()` — failed with "worker terminated". The error now reaches the caller and the chat keeps working. Available for all bindings.
- A rejected encoder or cross-encoder input no longer kills the worker. Text longer than the context window used to end it, so every later `encode()` or `rank()` failed too. The error now reaches the caller and the worker stays usable. Available for all bindings.
- **Godot:** `NobodyWhoTextToSpeech` no longer panics while loading a model. The load ran on `tokio::task::spawn_blocking`, which needs an active Tokio runtime, but `godot::task::spawn` runs on gdext's own executor; it now runs on a plain thread.
- **React Native:** Logs are now visible in Xcode on iOS.
- **Swift:** Logs are now visible in Xcode on iOS.

### Removed

- **Flutter:** Removed `ToolCallExtension` and `ToolCall.argumentsJson` as `ToolCall` is no longer opaque.

## [Python v2.0.0, Flutter v3.0.0, Godot v10.0.0, Kotlin v3.0.0, React Native v3.0.0, Swift v3.0.0] - 2026-08-20

### Added

- Added `dynamic_temperature`, `top_n_sigma` and `logit_bias` sampler steps.
- Batch embedding through `Encoder.encode_batch()`. Available for all bindings.
- Added `VoiceActivityDetection` for detecting when audio includes speech. Available for all bindings.
- **Kotlin:** the coroutines API is now exposed for library consumers.

### Changed

- `CrossEncoder.rank()` now batches documents internally making re-raking faster. Affects all bindings.
- Tool calling now uses Lark grammars with the llguidance sampler instead of GBNF, making tool-constrained generation noticeably faster — especially on large-vocabulary models — and pre-builds the tool-call sampler so the first tool-enabled response no longer stalls while the grammar compiles. No API changes. Available for all bindings.
- **Behavior change:** creating a chat with tools on a model whose tool-call format cannot be detected now fails at setup instead of silently falling back to unconstrained (unreliable) tool calling. Chats created without tools are unaffected. Available for all bindings.
- **Breaking:** `STT` renamed to `SpeechToText`, `Tts` renamed to `TextToSpeech`. Affects all bindings.

### Fixed

- Context shifting now measures the shortened history, avoiding unnecessary history deletion and repeated tokenization. Affects all bindings.
- Reworked allocation handling during chat inference, reducing allocation calls by 62% and allocated bytes by 91%.
- Contructor for STT was synchronous, replaced with `load` function to make async and keep conventions
- Prefix caching now works on token-level complete prefixes, speeding up prefill. Affects all bindings.
- Vision-language models using M-RoPe positional embeddings no longer desynchronize the prefix cache when re-encoding images. Affects all bindings.
- Available-memory detection no longer fails when the cgroup v2 root has no memory limit. Affects all bindings.
- **Android:** the C++ runtime is now linked statically, so no companion `libc++_shared.so` has to be shipped and no NDK is needed to build against the library. Affects all Android artifacts.
- **Flutter:** Android builds now package the libc and onnxruntime `.so` files they depend on.
- **Swift:** visionOS and watchOS builds fixed.

## [Python v1.7.0, Flutter v2.5.0, Godot v9.6.0, Kotlin v2.2.0, React Native v2.5.0, Swift v2.3.0] - 2026-07-30

### Added

- Chat now accepts a CPU thread count (`n_threads` / `threadCount` / `thread_count`), for leaving CPU headroom for other work. Defaults to the detected physical core count. Available for all bindings.
- Pocket TTS speech synthesis, including Hugging Face authentication for gated model files. Available for all bindings.
- Automatic model selection: pass `"auto"` as a model path to select a recommended model based on available memory. Available for all bindings
- MTP support for attention models with separate MTP files. This is mainly Gemma 4. Available for all bindings.

### Changed

- Inference now defaults to one thread per physical core (performance cores only, on Apple silicon) instead of one per logical CPU. Hyperthread siblings and efficiency cores pace the whole thread pool, so the old default was measurably slower — up to 2x on CPU-only generation. Affects all bindings.

### Fixed

- Grammar-constrained GBNF presets (`json` and the deprecated `grammar` preset) now apply the grammar before the truncation samplers. Previously, models whose top-k candidates contained no grammar-valid token (e.g. thinking models like Qwen3) silently crashed the process during generation. Affects all bindings.
- **Godot:** Windows debug builds now load the debug library. The `.gdextension` previously pointed the debug entry at the release DLL, so errors lacked stack traces.
- **Godot:** The distributable zip now includes the license file and stays under 1 GB (debug builds removed from the artifact) to meet the Godot Asset Store rules.

## [Python v1.6.0, Flutter v2.4.0, Godot v9.5.0, Kotlin v2.1.0, React Native v2.4.0, Swift v2.2.0] - 2026-07-13

### Added

- Offline text-to-speech through `Tts`, with Kokoro and Supertonic ONNX backends.
- Offline speech-to-text through `Stt`, with Whisper ONNX models.
- `Chat.getStats()` exposes context-window usage, while `Model.maxCtx()` returns the model's maximum context size.
- Tokenize messages and prompts without inferencing.
- Build prompts from JSON-serializable data.

### Fixed

- **Flutter:** Android builds are now compatible with Gradle 9.
- **Flutter:** Function-parsing failures provide clearer errors.
