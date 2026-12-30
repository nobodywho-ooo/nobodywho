---
title: Chat
description: A concise introduction to the Chat functionality of NobodyWho.
sidebar_position: 1
---

As you may have noticed in the [welcome guide](./), every interaction with your LLM starts by instantiating a `Chat` object.
In the following sections, we talk about which configuration options it has, and when to use them.w


## Creating a Chat 

There are two main ways of instantiating a `Chat` object and the difference lies in when the model file is loaded. 
The simplest way is using `Chat.fromPath` like so:

```dart 
final chat = await nobodywho.Chat.fromPath(modelPath: "./model.gguf");
```
This function is async since loading a model can take a bit of time, but this should not block the any of your UI.
Another way to achieve the same thing is to load the model seperately and then use the `Chat` constructor:

```dart
final model = await nobodywho.Model.load(modelPath: "./model.gguf");
final chat = nobodywho.Chat(model : model);
```

This allows for sharing the model between several `Chat` instances.

You can pass `"auto"` as `modelPath` to select a chat model based on available memory.

## Prompts and responses

The `Chat.ask()` function is central to NobodyWho. This function sends your message to the LLM, which then starts generating a response.

```dart
import "dart:io"
final chat = await nobodywho.Chat.fromPath(modelPath: "./model.gguf");
final response = await chat.ask("Is water wet?");
```

`ask` returns a `Future<TokenStream>`, which completes after prefilling the context, and throws if prefill fails.
If you want to start reading the response as soon as possible, you can just iterate over the `TokenStream`.
Each token is either an individual word or fragments of a word.

```dart continuation
await for (final token in response) {
   print(token);
}
```

If you just want to get the complete response, you can call `TokenStream.completed()`.
This will return the entire response string once the model is done generating its entire response.

```dart continuation
final fullResponse = await response.completed();
```

All of your messages and the model's responses are stored in the `Chat` object, so the next time you call `Chat.ask()`, it will remember the previous messages.

## Chat history

If you want to inspect the messages inside the `Chat` object, you can use `getChatHistory`.

```dart continuation
final msgs = await chat.getChatHistory();
print(msgs[0].content); // "Is water wet?"
```

Similarly, if you want to edit what messages are in the context, you can use `setChatHistory`:

```dart continuation
await chat.setChatHistory([
  nobodywho.userMessage("What is water?")
]);
```

## Chat completion

If you would rather pass the whole conversation on every call than let the `Chat` remember it, use `complete()`:

```dart continuation
final completion = await chat.complete([
  nobodywho.systemMessage("You are a helpful assistant."),
  nobodywho.userMessage("Who was the first person to walk on the moon?"),
  nobodywho.assistantMessage("Neil Armstrong."),
  nobodywho.userMessage("Which year did he do it?"),
]).completed();
print(completion);
```

You get back the same `TokenStream` as from `ask()`, so you can also `await for` over it.

The list you pass **becomes** the chat history, replacing whatever was there, and the response is added to it — so `ask()` continues that same conversation. A system message at the front sets the chat's system prompt; leave it out and the prompt already on the chat is kept.

A system message further in stays in the history, for the chat template to render in place. Not every model has a system role — those fold the system prompt into the first user message instead, and only a leading one can be folded, so generating throws an error telling you where to move the instruction.

The list must not be empty and must end in a user or tool message. Anything else throws.

### Per-turn settings

`complete()` also takes the chat's other settings as named arguments — `sampler`, `templateVariables` and `tools`. They follow the same rule as the system message: what you pass stays set, what you leave out is kept.

```dart continuation
await chat.complete(
  [nobodywho.userMessage("Name one fruit.")],
  sampler: nobodywho.SamplerPresets.greedy(),
  templateVariables: {"enable_thinking": false},
).completed();

// Both are now the chat's settings, so the next call need not repeat them
await chat.complete([nobodywho.userMessage("Name another.")]).completed();
```

Pass all three and the call no longer depends on what the chat is currently holding — useful if you drive it entirely through `complete()`.

Changing `tools` re-selects the chat template and rewrites the system-prompt region, so that turn re-prefills from near token zero. Set it when it changes, not on every call.

## System prompt

A system prompt is a special message put into the chat context, which should guide its overall behavior.
Some models ship with a built-in system prompt. If you don't specify a system prompt yourself, NobodyWho will fall back to using the model's default system prompt.

You can specify a system prompt when initializing a `Chat`:

```dart
import 'package:nobodywho/nobodywho.dart' as nobodywho;

final chat = await nobodywho.Chat.fromPath(
  modelPath: "./model.gguf",
  systemPrompt: "You are a mischievous assistant!"
);
```

This `systemPrompt` is then persisted until the chat context is `reset`.

## Context

The context is the text window which the LLM currently considers. Specifically this is the number of tokens the LLM keeps in memory for your current conversation.
As bigger context size means more computational overhead, it makes sense to constrain it. This can be done with `contextSize` setting, again at the time of creation:

```dart
final chat = await nobodywho.Chat.fromPath(
  modelPath: "./model.gguf",
  contextSize: 4096
);
```

The default value is `4096`, however this is mainly useful for short and simple conversations. Choosing the right context size is quite important and depends heavily on your use case. You can check the maximum context size the model was trained with using `model.maxCtx` — setting `contextSize` above this value has no benefit.

When a conversation fills the context window, NobodyWho removes older turns until the context is below half of `contextSize`. A turn includes a user message and everything before the next user message.

System messages are always kept. By default, NobodyWho also keeps the first turn and the last two turns. The KV cache is updated automatically.

Use `ContextShiftOptions` to adjust this behavior:

- `target`: Remove turns until the context is below this limit. Use `ShiftTarget.fraction(...)` with a value between 0 and 1 for a fraction of `contextSize`, or `ShiftTarget.tokens(...)` with a count below `contextSize` for a token count. Defaults to half of `contextSize`. Whole turns are removed, so the resulting size may be smaller. A higher value, such as 0.9, removes fewer turns but may trigger more frequent shifts.
- `keepFirstTurns`: Number of initial turns to keep. Defaults to 1. Increase this to preserve more of the opening conversation.
- `keepLastTurns`: Number of recent turns to keep. Defaults to 2. Must be at least 1, so the message being answered is always kept.

Example:

```dart
final chat = await nobodywho.Chat.fromPath(
  modelPath: "./model.gguf",
  contextSize: 4096,
  contextShift: nobodywho.ContextShiftOptions(
    keepFirstTurns: 1,
    keepLastTurns: 4,
    target: nobodywho.ShiftTarget.fraction(0.75),
  ),
);
```

To turn context shifting off, pass `ContextShiftOptions(enabled: false)`; a full context then throws instead. The options can also be changed on an existing chat:

```dart continuation
await chat.setContextShift(nobodywho.ContextShiftOptions(enabled: false));
```

Again, `contextSize` is fixed to the `Chat` instance, so it is currently not possible to change the size after `Chat` is created. To reset the current context content, just call `resetContext()` with the new system prompt and potentially changed tools.

```dart continuation
await chat.resetContext(systemPrompt: "New system prompt", tools: []);
```

If you don't want to change the already set defaults (`systemPrompt`, `tools`), but only reset the context, then go for `resetHistory`.

To inspect how much of the context is currently in use, call `getStats()`:

```dart continuation
final stats = await chat.getStats();
print("Using ${stats.contextUsed} of ${stats.contextSize} tokens");
```

## CPU threads

When layers run on the CPU, NobodyWho picks a thread count for you: one per *performance* core,
not one per logical CPU. Hyperthread siblings and efficiency cores end up pacing the whole
thread pool, so using every CPU is usually slower — see [LLM Basics](/docs/llm-basics#cpu-threads)
for the numbers.

Override it with `threadCount` when you want to leave CPU headroom for the rest of your app —
often a good idea on phones, where the big cores are also driving the UI:

```dart
final chat = await nobodywho.Chat.fromPath(
  modelPath: "./model.gguf",
  threadCount: 4
);
```

Leave it unset to keep the detected default. Values above the device's CPU count are clamped,
and it has little effect when the model is offloaded to the GPU.

## Sharing model between contexts

There are scenarios where you would like to keep separate chat contexts (e.g. for every user of your app), but have only one model loaded. In this case you must load the model 
seperately from creating the `Chat` instance.

For this use case, instead of the path to the `.gguf` model, you can pass in `Model` object, which can be shared between multiple `Chat` instances.

```dart
import 'package:nobodywho/nobodywho.dart' as nobodywho;

final model = await nobodywho.Model.load(modelPath: './model.gguf');
final chat1 = nobodywho.Chat(model: model);
final chat2 = nobodywho.Chat(model: model);
...
```

NobodyWho will then take care of the separation, such that your chat histories won't collide or interfere with each other, while having only one model loaded.

## GPU
When instantiating `Model` or using `Chat.fromPath` you have the option to disable/enable GPU acceleration. This can be done as:
```dart
final model = await nobodywho.Model.load(modelPath: './model.gguf', useGpu: true);
```
or 
```dart
final chat = await nobodywho.Chat.fromPath(modelPath: './model.gguf', useGpu : false);
```
By defualt `useGpu` is set to true.
So far, NobodyWho relies purely on [Vulkan](https://www.vulkan.org), however support
of more architectures is planned (for details check out our [issues](https://github.com/nobodywho-ooo/nobodywho/issues) or join us on [Discord](https://discord.gg/qhaMc2qCYB)).

## Speculative decoding (MTP)

Some models come with **MTP** (Multi-Token Prediction) draft heads that let the target model verify several candidate tokens per forward pass. See [LLM Basics](/docs/llm-basics#speculative-decoding-mtp) for the underlying idea.

Load the model with a compatible draft-heads gguf (e.g. `mtp-gemma-4-E2B-it.gguf` for Gemma-4-E2B) and pass an `MtpConfig` when constructing the chat:

```dart
import 'package:nobodywho/nobodywho.dart' as nobodywho;

final model = await nobodywho.Model.load(
  modelPath: "./gemma-4-e2b.gguf",
  draftModelPath: "./mtp-gemma-4-e2b.gguf",
);
// MtpConfig() uses the default drafter tuning; tune with MtpConfig(kMax: ..., pMin: ...)
final chat = nobodywho.Chat(model: model, mtp: const nobodywho.MtpConfig());
```

`Chat.fromPath` accepts the same two parameters if you don't need to share the model:

```dart
final chat = await nobodywho.Chat.fromPath(
  modelPath: "./gemma-4-e2b.gguf",
  draftModelPath: "./mtp-gemma-4-e2b.gguf",
  mtp: const nobodywho.MtpConfig(),
);
```

Loading the draft heads adds around 5% to VRAM usage.

Models picked by `"auto"` already use MTP if their file includes MTP layers, drafting one token at a time. Pass `mtp: const nobodywho.MtpConfig(kMax: 0)` to turn it off, or your own `MtpConfig` to tune it.

:::warning
Benchmark before enabling. MTP can hurt performance on Apple Silicon (Metal) and on high-entropy workloads like creative prose.
:::

## Template Variables

Chat templates are used internally by models to format conversation history into the expected prompt format. Different models may support different template variables that control specific behaviors. Template variables are boolean flags passed to the chat template that can enable or disable certain features.

### Using Template Variables

You can set template variables when creating a chat or modify them on existing instances:

```dart
final chat = await nobodywho.Chat.fromPath(
  modelPath: "./model.gguf",
  templateVariables: {"enable_thinking": true}
);
```

You can also modify template variables on an existing chat instance:

```dart continuation
// Set a single template variable
await chat.setTemplateVariable("enable_thinking", true);

// Set multiple template variables at once
await chat.setTemplateVariables({
    "enable_thinking": true,
    "verbose_mode": false
});

// Get current template variables
final variables = await chat.getTemplateVariables();
print(variables); // {enable_thinking: true, verbose_mode: false}
```

With the next message sent, the updated settings will be propagated to the model.

### Example: Qwen3 and Qwen3.5 Reasoning

The Qwen3 and Qwen3.5 model families support the `enable_thinking` template variable, which controls whether the model should engage in explicit reasoning steps before answering:

```dart
final chat = await nobodywho.Chat.fromPath(
  modelPath: "./model.gguf",
  templateVariables: {"enable_thinking": true}
);
final response = await chat.ask("Solve this logic puzzle: ...");
```

When `enable_thinking` is enabled, these models will show their reasoning process before providing the final answer.

### Model-Specific Variables

Different models may support different template variables depending on their chat template implementation. The available variables and their effects depend entirely on how the model's chat template is designed. Check your model's documentation to see which template variables are supported.

:::info
Note that template variables are model-specific. If a model's chat template doesn't use a specific variable, that variable will be ignored gracefully.
:::

### Backward Compatibility

For backward compatibility, the deprecated `allowThinking` parameter is still available but internally sets the `enable_thinking` template variable:

```dart
// Deprecated - use templateVariables instead
final chat = await nobodywho.Chat.fromPath(
  modelPath: "./model.gguf",
  allowThinking: true
);
```

