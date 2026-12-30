---
title: Chat
description: A concise introduction to the Chat functionality of NobodyWho.
sidebar_position: 1
---

As you may have noticed in the [welcome guide](./), every interaction with your LLM starts by creating a `Chat` object.
In the following sections, we talk about which configuration options it has, and when to use them.

## Creating a Chat

There are two main ways of creating a `Chat` object and the difference lies in when the model file is loaded.
The simplest way is using `Chat.fromPath`:

```typescript
import { Chat } from "react-native-nobodywho";

const chat = await Chat.fromPath({ modelPath: "/path/to/model.gguf" });
```

This function is async since loading a model can take a bit of time, but this should not block any of your UI.
Another way to achieve the same thing is to load the model separately and then use the `Chat` constructor:

```typescript
import { Model, Chat } from "react-native-nobodywho";

const model = await Model.load({ modelPath: "/path/to/model.gguf" });
const chat = new Chat({ model });
```

This allows for sharing the model between several `Chat` instances.

You can pass `"auto"` as `modelPath` to select a chat model based on available memory.

## Prompts and responses

The `chat.ask()` function is central to NobodyWho. This function sends your message to the LLM, which then starts generating a response.

```typescript
const chat = await Chat.fromPath({ modelPath: "/path/to/model.gguf" });
const response = await chat.ask("Is water wet?");
```

`ask` returns a promise of a `TokenStream`, which resolves after prefilling the context, and rejects if prefill fails.
If you want to start reading the response as soon as possible, you can iterate over the `TokenStream` using `for await`.
Each token is either an individual word or a fragment of a word.

```typescript
for await (const token of response) {
  console.log(token);
}
```

If you just want to get the complete response, you can call `completed()`.
This will return the entire response string once the model is done generating.

```typescript
const fullResponse = await response.completed();
```

All of your messages and the model's responses are stored in the `Chat` object, so the next time you call `chat.ask()`, it will remember the previous messages.

## Chat history

If you want to inspect the messages inside the `Chat` object, you can use `getChatHistory`.

```typescript
const msgs = await chat.getChatHistory();
console.log(msgs[0]); // The first message
```

Similarly, if you want to edit what messages are in the context, you can use `setChatHistory`:

```typescript
await chat.setChatHistory([
  { role: "user", content: "What is water?" },
]);
```

## Chat completion

If you would rather pass the whole conversation on every call than let the `Chat` remember it, use `complete()`:

```typescript
const stream = await chat.complete([
  { role: "system", content: "You are a helpful assistant." },
  { role: "user", content: "Who was the first person to walk on the moon?" },
  { role: "assistant", content: "Neil Armstrong." },
  { role: "user", content: "Which year did he do it?" },
]);
const response = await stream.completed();
```

You get back the same `TokenStream` as from `ask()`, so you can also `for await` over it.

The list you pass **becomes** the chat history, replacing whatever was there, and the response is added to it — so `ask()` continues that same conversation. A system message at the front sets the chat's system prompt; leave it out and the prompt already on the chat is kept.

A system message further in stays in the history, for the chat template to render in place. Not every model has a system role — those fold the system prompt into the first user message instead, and only a leading one can be folded, so generating throws an error telling you where to move the instruction.

The list must not be empty and must end in a user or tool message. Anything else throws.

### Per-turn settings

`complete()` takes an optional `Options` carrying the chat's other settings. It follows the same rule as the system message: what it sets stays set, what it leaves out is kept.

```typescript
let stream = await chat.complete([{ role: "user", content: "Name one fruit." }], {
  sampler: SamplerPresets.greedy(),
  templateVariables: { enable_thinking: false },
});
await stream.completed();

// Both are now the chat's settings, so the next call need not repeat them
stream = await chat.complete([{ role: "user", content: "Name another." }]);
await stream.completed();
```

Fill in all three fields and the call no longer depends on what the chat is currently holding — useful if you drive it entirely through `complete()`.

Changing `tools` re-selects the chat template and rewrites the system-prompt region, so that turn re-prefills from near token zero. Set it when it changes, not on every call.

## System prompt

A system prompt is a special message put into the chat context, which should guide its overall behavior.
Some models ship with a built-in system prompt. If you don't specify a system prompt yourself, NobodyWho will fall back to using the model's default system prompt.

You can specify a system prompt when creating a `Chat`:

```typescript
import { Chat } from "react-native-nobodywho";

const chat = await Chat.fromPath({
  modelPath: "/path/to/model.gguf",
  systemPrompt: "You are a mischievous assistant!",
});
```

This `systemPrompt` is then persisted until the chat context is reset.

## Context

The context is the text window which the LLM currently considers. Specifically this is the number of tokens the LLM keeps in memory for your current conversation.
A bigger context size means more computational overhead, so it makes sense to constrain it. This can be done with the `contextSize` setting at creation time:

```typescript
const chat = await Chat.fromPath({
  modelPath: "/path/to/model.gguf",
  contextSize: 4096,
});
```

The default value is `4096`, however this is mainly useful for short and simple conversations. Choosing the right context size is quite important and depends heavily on your use case. You can check the maximum context size the model was trained with using `model.maxCtx` — setting `contextSize` above this value has no benefit.

When a conversation fills the context window, NobodyWho removes older turns until the context is below half of `contextSize`. A turn includes a user message and everything before the next user message.

System messages are always kept. By default, NobodyWho also keeps the first turn and the last two turns. The KV cache is updated automatically.

Use the `contextShift` option to adjust this behavior:

- `target`: Remove turns until the context is below this limit. Use `ShiftTarget.Fraction.new({ fraction })` with a value between 0 and 1 for a fraction of `contextSize`, or `ShiftTarget.Tokens.new({ tokens })` with a count below `contextSize` for a token count. Defaults to half of `contextSize`. Whole turns are removed, so the resulting size may be smaller. A higher value, such as 0.9, removes fewer turns but may trigger more frequent shifts.
- `keepFirstTurns`: Number of initial turns to keep. Defaults to 1. Increase this to preserve more of the opening conversation.
- `keepLastTurns`: Number of recent turns to keep. Defaults to 2. Must be at least 1, so the message being answered is always kept.

Example:

```typescript
import { Chat, ShiftTarget } from "react-native-nobodywho";

const chat = await Chat.fromPath({
  modelPath: "/path/to/model.gguf",
  contextSize: 4096,
  contextShift: {
    keepFirstTurns: 1,
    keepLastTurns: 4,
    target: ShiftTarget.Fraction.new({ fraction: 0.75 }),
  },
});
```

To turn context shifting off, pass `contextShift: { enabled: false }`; a full context then throws instead. The options can also be changed on an existing chat:

```typescript continuation
await chat.setContextShift({ enabled: false });
```

To reset the current context content, call `resetContext()` with a new system prompt and potentially changed tools.

```typescript
await chat.resetContext({ systemPrompt: "New system prompt", tools: [] });
```

If you don't want to change the already set defaults (`systemPrompt`, `tools`), but only reset the context, then go for `resetHistory`.

To inspect how much of the context is currently in use, call `getStats()`:

```typescript continuation
const stats = await chat.getStats();
console.log(`Using ${stats.contextUsed} of ${stats.contextSize} tokens`);
```

## CPU threads

When layers run on the CPU, NobodyWho picks a thread count for you: one per *performance* core,
not one per logical CPU. Efficiency cores end up pacing the whole thread pool, so using every
CPU is usually slower — see [LLM Basics](/docs/llm-basics#cpu-threads) for the numbers.

Override it with `threadCount` when you want to leave CPU headroom for the rest of your app —
often a good idea on phones, where the big cores are also driving the UI:

```typescript
const chat = await Chat.fromPath({
  modelPath: "/path/to/model.gguf",
  threadCount: 4,
});
```

Omit it to keep the detected default. Values above the device's CPU count are clamped, and it
has little effect when the model is offloaded to the GPU.

## Sharing model between contexts

There are scenarios where you would like to keep separate chat contexts (e.g. for every user of your app), but have only one model loaded. In this case you must load the model separately from creating the `Chat` instance.

```typescript
import { Model, Chat } from "react-native-nobodywho";

const model = await Model.load({ modelPath: "/path/to/model.gguf" });
const chat1 = new Chat({ model });
const chat2 = new Chat({ model });
```

NobodyWho will then take care of the separation, such that your chat histories won't collide or interfere with each other, while having only one model loaded.

## GPU

When using `Model.load` or `Chat.fromPath` you have the option to disable/enable GPU acceleration:

```typescript
const model = await Model.load({ modelPath: "/path/to/model.gguf", useGpu: false });
```

or

```typescript
const chat = await Chat.fromPath({
  modelPath: "/path/to/model.gguf",
  useGpu: false,
});
```

By default `useGpu` is set to `true`.

## Speculative decoding (MTP)

Some models come with **MTP** (Multi-Token Prediction) draft heads that let the target model verify several candidate tokens per forward pass. See [LLM Basics](/docs/llm-basics#speculative-decoding-mtp) for the underlying idea.

Load the model with a compatible draft-heads gguf (e.g. `mtp-gemma-4-E2B-it.gguf` for Gemma-4-E2B) and pass an `mtp` config when constructing the chat:

```typescript
import { Model, Chat } from "react-native-nobodywho";

const model = await Model.load({
  modelPath: "/path/to/gemma-4-e2b.gguf",
  draftModelPath: "/path/to/mtp-gemma-4-e2b.gguf",
});
// `{}` uses the default drafter tuning; override fields with e.g. `{ kMax: 5 }`
const chat = new Chat({ model, mtp: {} });
```

`Chat.fromPath` accepts the same two options if you don't need to share the model:

```typescript
const chat = await Chat.fromPath({
  modelPath: "/path/to/gemma-4-e2b.gguf",
  draftModelPath: "/path/to/mtp-gemma-4-e2b.gguf",
  mtp: {},
});
```

Loading the draft heads adds around 5% to VRAM usage.

Models picked by `"auto"` already use MTP if their file includes MTP layers, drafting one token at a time. Pass `mtp: { kMax: 0 }` to turn it off, or your own `mtp` config to tune it.

:::warning
Benchmark before enabling. MTP can hurt performance on Apple Silicon (Metal) and on high-entropy workloads like creative prose.
:::

## Template Variables

Chat templates are used internally by models to format conversation history into the expected prompt format. Different models may support different template variables that control specific behaviors. Template variables are boolean flags passed to the chat template that can enable or disable certain features.

### Using Template Variables

You can set template variables when creating a chat or modify them on existing instances:

```typescript
const chat = await Chat.fromPath({
  modelPath: "/path/to/model.gguf",
  templateVariables: { enable_thinking: true },
});
```

You can also modify template variables on an existing chat instance:

```typescript
// Set a single template variable
await chat.setTemplateVariable("enable_thinking", true);

// Get current template variables
const variables = await chat.getTemplateVariables();
console.log(variables); // Map { "enable_thinking" => true }
```

With the next message sent, the updated settings will be propagated to the model.

### Example: Qwen3 and Qwen3.5 Reasoning

The Qwen3 and Qwen3.5 model families support the `enable_thinking` template variable, which controls whether the model should engage in explicit reasoning steps before answering:

```typescript
const chat = await Chat.fromPath({
  modelPath: '/path/to/model.gguf',
  templateVariables: { enable_thinking: true },
});
const response = await chat.ask("Solve this logic puzzle: ...");
```

When `enable_thinking` is enabled, these models will show their reasoning process before providing the final answer.

### Model-Specific Variables

Different models may support different template variables depending on their chat template implementation. The available variables and their effects depend entirely on how the model's chat template is designed. Check your model's documentation to see which template variables are supported.

:::info
Note that template variables are model-specific. If a model's chat template doesn't use a specific variable, that variable will be ignored gracefully.

:::