import builtins
import os
import typing
from collections.abc import Sequence
from os import PathLike
from pathlib import Path
from typing import Final, final

T = typing.TypeVar(
    "T", str, typing.Awaitable[str]
)  # Type variable for tool return types (sync str or async Awaitable[str])

@final
class Audio:
    """
    An `Audio` prompt part, used to build multimodal `Prompt`s.

    Example:
        prompt = Prompt([Text("Transcribe this:"), Audio("./clip.wav")])
    """
    def __new__(cls, /, path: "os.PathLike | str") -> "Audio": ...
    def __repr__(self, /) -> str: ...
    @property
    def path(self, /) -> str: ...

@final
class Chat:
    """
    `Chat` is a general-purpose class for interacting with instruction-tuned conversational LLMs.
    It should be initialized with a turn-taking LLM, which includes a chat template.
    On a `Chat` instance, you can call `.ask()` with the prompt you intend to pass to the model,
    which returns a `TokenStream`, representing the generated response.
    `Chat` also supports calling tools.
    When initializing a `Chat`, you can also specify additional generation configuration, like
    what tools to provide, what sampling strategy to use for choosing tokens, what system prompt
    to use, whether to allow extended thinking, etc.
    See `ChatAsync` for the async version of this class.
    """
    def __new__(
        cls,
        /,
        model: "Model | os.PathLike | str",
        n_ctx: int = 4096,
        system_prompt: str | None = None,
        template_variables: "dict[str, bool]" = ...,
        tools: "list[Tool]" = ...,
        sampler: "SamplerConfig | None" = None,
        allow_thinking: "bool | None" = None,
        mtp: "MtpConfig | None" = None,
        n_threads: "int | None" = None,
        context_shift: "ContextShiftOptions | None" = None,
    ) -> "Chat":
        """
        Create a new Chat instance for conversational text generation.

        Args:
            model: A chat model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
            n_ctx: Context size (maximum conversation length in tokens). Defaults to 4096.
            system_prompt: System message to guide the model's behavior. Defaults to empty string.
            template_variables: Dict of template variables to pass to the chat template (e.g., {"enable_thinking": True}). Defaults to empty dict.
            tools: List of Tool instances the model can call. Defaults to empty list.
            sampler: SamplerConfig for token selection. If not given, sampling settings
                embedded in the model file (general.sampling.* metadata) are used when
                present, otherwise SamplerConfig.default().
            allow_thinking: DEPRECATED. Use template_variables={"enable_thinking": True} instead. If set, overrides enable_thinking in template_variables.
            mtp: Optional MtpConfig to enable MTP speculative decoding on this chat.
                Requires the `Model` to have been loaded with a compatible
                `draft_model_path`. Adds around 5% to VRAM usage. Defaults to None.
            n_threads: Number of CPU threads to use for inference. Defaults to None, which
                detects the host's physical core count (performance cores only, on Apple
                silicon) — hyperthreads and efficiency cores slow inference down. Set it
                lower to leave CPU headroom for other work. Clamped to the logical CPU count.
            context_shift: ContextShiftOptions for forgetting old turns when the context is
                full. Defaults to None, which uses the default options.

        Returns:
            A Chat instance

        Raises:
            RuntimeError: If the model cannot be loaded
        """
    def ask(self, /, prompt: "str | Prompt") -> "TokenStream":
        """
        Send a message to the model and get a streaming response.

        Args:
            prompt: The user prompt to send (plain text or a multimodal Prompt)

        Blocks while the context is prefilled, then returns the stream.

        Returns:
            A TokenStream that yields tokens as they are generated

        Raises:
            ValueError: If prefilling the context fails
        """
    def complete(
        self,
        /,
        messages: "list[dict]",
        *,
        sampler: "SamplerConfig | None" = None,
        template_variables: "dict[str, bool] | None" = None,
        tools: "list[Tool] | None" = None,
    ) -> "TokenStream":
        """
        Answer a full list of messages, replacing the chat history.

        The list is the entire conversation, used exactly as given. A system message at
        the front sets the chat's system prompt; leave it out and the prompt already on
        the chat is kept. A later one stays in the history, for the chat template to
        render in place. The response is added to the history, and the next `ask()`
        continues from there.

        The keyword arguments follow the same rule for the chat's other settings.

        Args:
            messages: List of message dicts, each with a 'role' ('system', 'user',
                      'assistant' or 'tool') and a 'content'. A 'tool' message also
                      needs the 'name' of the tool it answers. Must not be empty and
                      must end in a user or tool message.
            sampler: SamplerConfig to use from this turn on.
            template_variables: Replaces the chat's template variables entirely.
            tools: Tools to use from this turn on. Re-selects the chat template, so
                   the turn re-prefills from near token zero. [] removes the tools.

        Returns:
            A TokenStream that yields tokens as they are generated

        Raises:
            ValueError: If the message format or the conversation shape is invalid,
                or prefilling the context fails
        """
    def get_chat_history(self, /) -> "list[dict]":
        """
        Get the current chat history as a list of message dictionaries.

        Returns:
            List of message dicts, each with 'role' (str) and 'content' (str) keys.
            Example: [{"role": "user", "content": "Hello"}, {"role": "assistant", "content": "Hi!"}]

        Raises:
            RuntimeError: If retrieval fails
        """
    def get_sampler_config(self, /) -> SamplerConfig:
        """
        Get the current sampler configuration.

        Returns:
            The current SamplerConfig used for token selection

        Raises:
            RuntimeError: If the sampler config cannot be retrieved
        """
    def get_system_prompt(self, /) -> str | None:
        """
        Get the current system prompt.

        Returns:
            The current system prompt, or None if not set

        Raises:
            RuntimeError: If the system prompt cannot be retrieved
        """
    def get_template_variables(self, /) -> dict[str, bool]:
        """
        Get all template variables.

        Returns:
            Dict of template variable names to boolean values

        Raises:
            RuntimeError: If the variables cannot be retrieved
        """
    def mtp_acceptance_rate(self, /) -> float | None:
        """
        MTP draft acceptance rate for the most recent generation, in [0.0, 1.0].

        Resets each generation. None when MTP is disabled or no drafts were proposed.

        Returns:
            Optional[float]
        """
    def reset(self, /, system_prompt: str | None, tools: Sequence[Tool]) -> None:
        """
        Reset the conversation with a new system prompt and tools. Clears all chat history.

        Args:
            system_prompt: New system message to guide the model's behavior
            tools: New list of Tool instances the model can call

        Raises:
            RuntimeError: If reset fails
        """
    def reset_history(self, /) -> None:
        """
        Clear the chat history while keeping the system prompt and tools unchanged.

        Raises:
            RuntimeError: If reset fails
        """
    def set_allow_thinking(self, /, allow_thinking: bool) -> None:
        """
        DEPRECATED: Use set_template_variable("enable_thinking", value) instead.

        Enable or disable extended reasoning tokens for supported models.

        Args:
            allow_thinking: If True, allows extended reasoning tokens

        Raises:
            ValueError: If the setting cannot be changed
        """
    def set_chat_history(self, /, msgs: "list[dict]") -> "None":
        """
        Replace the chat history with a new list of messages.

        Args:
            msgs: List of message dicts, each with 'role' (str) and 'content' (str) keys.
                  Example: [{"role": "user", "content": "Hello"}, {"role": "assistant", "content": "Hi!"}]

        Raises:
            ValueError: If message format is invalid
            RuntimeError: If setting history fails
        """
    def set_context_shift(self, /, options: ContextShiftOptions) -> None:
        """
        Update how old turns are forgotten when the context is full.

        Args:
            options: New ContextShiftOptions

        Raises:
            RuntimeError: If the options are invalid for this chat's context size
        """
    def set_sampler_config(self, /, sampler: SamplerConfig) -> None:
        """
        Update the sampler configuration without resetting chat history.

        Args:
            sampler: New SamplerConfig for token selection

        Raises:
            RuntimeError: If the sampler config cannot be changed
        """
    def set_system_prompt(self, /, system_prompt: str | None) -> None:
        """
        Update the system prompt without resetting chat history.

        Args:
            system_prompt: New system message to guide the model's behavior

        Raises:
            RuntimeError: If the system prompt cannot be changed
        """
    def set_template_variable(self, /, name: str, value: bool) -> None:
        """
        Set a single template variable

        Args:
            name: The name of the template variable (e.g., "enable_thinking")
            value: The boolean value for the variable

        Raises:
            RuntimeError: If the variable cannot be set
        """
    def set_template_variables(self, /, variables: dict[str, bool]) -> None:
        """
        Set all template variables, replacing any existing ones.

        Args:
            variables: Dict of template variable names to boolean values

        Raises:
            RuntimeError: If the variables cannot be set
        """
    def set_tools(self, /, tools: Sequence[Tool]) -> None:
        """
        Update the list of tools available to the model without resetting chat history.

        Args:
            tools: New list of Tool instances the model can call

        Raises:
            RuntimeError: If updating tools fails
        """
    def stats(self, /) -> "ChatStats":
        """
        Get context usage statistics.

        Returns:
            ChatStats with context_size and context_used fields
        """
    def stop_generation(self, /) -> None:
        """
        Stop the current text generation immediately.

        This can be used to cancel an in-progress generation if the response is taking too long
        or is no longer needed.
        """
    def tokenize(self, /, prompt: "str | Prompt") -> "list[int | None]":
        """
        Tokenize a prompt and return token IDs.

        Text tokens are returned as integers. Media embedding slots (images, audio)
        are returned as None — one None per context slot consumed.

        Note: tokenizing a prompt with images requires loading and processing those
        images through the projection model, so it is not a free operation.

        Args:
            prompt: The text or multimodal Prompt to tokenize

        Returns:
            list[int | None] — token IDs for text, None for each media embedding slot

        Raises:
            RuntimeError: If tokenization fails
        """

@final
class ChatAsync:
    """
    This is the async version of the `Chat` class.
    See the docs for the `Chat` class for more information.
    """
    def __new__(
        cls,
        /,
        model: "Model | os.PathLike | str",
        n_ctx: int = 4096,
        system_prompt: str | None = None,
        template_variables: "dict[str, bool]" = ...,
        tools: "list[Tool]" = ...,
        sampler: "SamplerConfig | None" = None,
        allow_thinking: "bool | None" = None,
        mtp: "MtpConfig | None" = None,
        n_threads: "int | None" = None,
        context_shift: "ContextShiftOptions | None" = None,
    ) -> "ChatAsync":
        """
        Create a new async Chat instance for conversational text generation.

        Args:
            model: A chat model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
            n_ctx: Context size (maximum conversation length in tokens). Defaults to 4096.
            system_prompt: System message to guide the model's behavior. Defaults to empty string.
            template_variables: Dict of template variables to pass to the chat template (e.g., {"enable_thinking": True}). Defaults to empty dict.
            tools: List of Tool instances the model can call. Defaults to empty list.
            sampler: SamplerConfig for token selection. If not given, sampling settings
                embedded in the model file (general.sampling.* metadata) are used when
                present, otherwise SamplerConfig.default().
            allow_thinking: DEPRECATED. Use template_variables={"enable_thinking": True} instead. If set, overrides enable_thinking in template_variables.
            mtp: Optional MtpConfig to enable MTP speculative decoding on this chat.
                Requires the `Model` to have been loaded with a compatible
                `draft_model_path`. Adds around 5% to VRAM usage. Defaults to None.
            n_threads: Number of CPU threads to use for inference. Defaults to None, which
                detects the host's physical core count (performance cores only, on Apple
                silicon) — hyperthreads and efficiency cores slow inference down. Set it
                lower to leave CPU headroom for other work. Clamped to the logical CPU count.
            context_shift: ContextShiftOptions for forgetting old turns when the context is
                full. Defaults to None, which uses the default options.

        Returns:
            A ChatAsync instance

        Raises:
            RuntimeError: If the model cannot be loaded
        """
    async def ask(self, /, prompt: "str | Prompt") -> "TokenStreamAsync":
        """
        Send a message to the model and get a streaming response asynchronously.

        Args:
            prompt: The user prompt to send (plain text or a multimodal Prompt)

        Resolves after prefilling the context.

        Returns:
            A TokenStreamAsync that yields tokens as they are generated

        Raises:
            ValueError: If prefilling the context fails
        """
    async def complete(
        self,
        /,
        messages: "list[dict]",
        *,
        sampler: "SamplerConfig | None" = None,
        template_variables: "dict[str, bool] | None" = None,
        tools: "list[Tool] | None" = None,
    ) -> "TokenStreamAsync":
        """
        Answer a full list of messages, replacing the chat history.

        The list is the entire conversation, used exactly as given. A system message at
        the front sets the chat's system prompt; leave it out and the prompt already on
        the chat is kept. A later one stays in the history, for the chat template to
        render in place. The response is added to the history, and the next `ask()`
        continues from there.

        The keyword arguments follow the same rule for the chat's other settings.

        Args:
            messages: List of message dicts, each with a 'role' ('system', 'user',
                      'assistant' or 'tool') and a 'content'. A 'tool' message also
                      needs the 'name' of the tool it answers. Must not be empty and
                      must end in a user or tool message.
            sampler: SamplerConfig to use from this turn on.
            template_variables: Replaces the chat's template variables entirely.
            tools: Tools to use from this turn on. Re-selects the chat template, so
                   the turn re-prefills from near token zero. [] removes the tools.

        Returns:
            A TokenStreamAsync that yields tokens as they are generated

        Raises:
            ValueError: If the message format or the conversation shape is invalid,
                or prefilling the context fails
        """
    async def get_chat_history(self, /) -> "list[dict]":
        """
        Get the current chat history as a list of message dictionaries.

        Returns:
            List of message dicts, each with 'role' (str) and 'content' (str) keys.
            Example: [{"role": "user", "content": "Hello"}, {"role": "assistant", "content": "Hi!"}]

        Raises:
            RuntimeError: If retrieval fails
        """
    async def get_sampler_config(self, /) -> SamplerConfig:
        """
        Get the current sampler configuration.

        Returns:
            The current SamplerConfig used for token selection

        Raises:
            RuntimeError: If the sampler config cannot be retrieved
        """
    async def get_system_prompt(self, /) -> str | None:
        """
        Get the current system prompt.

        Returns:
            The current system prompt, or None if not set

        Raises:
            RuntimeError: If the system prompt cannot be retrieved
        """
    async def get_template_variables(self, /) -> dict[str, bool]:
        """
        Get all template variables.

        Returns:
            Dict of template variable names to boolean values

        Raises:
            RuntimeError: If the variables cannot be retrieved
        """
    async def mtp_acceptance_rate(self, /) -> float | None:
        """
        MTP draft acceptance rate for the most recent generation, in [0.0, 1.0].

        Resets each generation. None when MTP is disabled or no drafts were proposed.

        Returns:
            Optional[float]
        """
    async def reset(self, /, system_prompt: str | None, tools: Sequence[Tool]) -> None:
        """
        Reset the conversation with a new system prompt and tools. Clears all chat history.

        Args:
            system_prompt: New system message to guide the model's behavior
            tools: New list of Tool instances the model can call

        Raises:
            RuntimeError: If reset fails
        """
    async def reset_history(self, /) -> None:
        """
        Clear the chat history while keeping the system prompt and tools unchanged.

        Raises:
            RuntimeError: If reset fails
        """
    async def set_allow_thinking(self, /, allow_thinking: bool) -> None:
        """
        DEPRECATED: Use set_template_variable("enable_thinking", value) instead.

        Enable or disable extended reasoning tokens for supported models.

        Args:
            allow_thinking: If True, allows extended reasoning tokens

        Raises:
            ValueError: If the setting cannot be changed
        """
    async def set_chat_history(self, /, msgs: "list[dict]") -> "None":
        """
        Replace the chat history with a new list of messages.

        Args:
            msgs: List of message dicts, each with 'role' (str) and 'content' (str) keys.
                  Example: [{"role": "user", "content": "Hello"}, {"role": "assistant", "content": "Hi!"}]

        Raises:
            ValueError: If message format is invalid
            RuntimeError: If setting history fails
        """
    async def set_context_shift(self, /, options: ContextShiftOptions) -> None:
        """
        Update how old turns are forgotten when the context is full.

        Args:
            options: New ContextShiftOptions

        Raises:
            RuntimeError: If the options are invalid for this chat's context size
        """
    async def set_sampler_config(self, /, sampler: SamplerConfig) -> None:
        """
        Update the sampler configuration without resetting chat history.

        Args:
            sampler: New SamplerConfig for token selection

        Raises:
            RuntimeError: If the sampler config cannot be changed
        """
    async def set_system_prompt(self, /, system_prompt: str | None) -> None:
        """
        Update the system prompt without resetting chat history.

        Args:
            system_prompt: New system message to guide the model's behavior

        Raises:
            RuntimeError: If the system prompt cannot be changed
        """
    async def set_template_variable(self, /, name: str, value: bool) -> None:
        """
        Set a single template variable.

        Args:
            name: The name of the template variable (e.g., "enable_thinking")
            value: The boolean value for the variable

        Raises:
            RuntimeError: If the variable cannot be set
        """
    async def set_template_variables(self, /, variables: dict[str, bool]) -> None:
        """
        Set all template variables, replacing any existing ones.

        Args:
            variables: Dict of template variable names to boolean values

        Raises:
            RuntimeError: If the variables cannot be set
        """
    async def set_tools(self, /, tools: Sequence[Tool]) -> None:
        """
        Update the list of tools available to the model without resetting chat history.

        Args:
            tools: New list of Tool instances the model can call

        Raises:
            RuntimeError: If updating tools fails
        """
    async def stats(self, /) -> "ChatStats":
        """
        Get context usage statistics.

        Returns:
            ChatStats with context_size and context_used fields
        """
    async def stop_generation(self, /) -> None:
        """
        Stop the current text generation immediately.

        This can be used to cancel an in-progress generation if the response is taking too long
        or is no longer needed.
        """
    async def tokenize(self, /, prompt: "str | Prompt") -> "list[int | None]":
        """
        Tokenize a prompt and return token IDs.

        Text tokens are returned as integers. Media embedding slots (images, audio)
        are returned as None — one None per context slot consumed.

        Note: tokenizing a prompt with images requires loading and processing those
        images through the projection model, so it is not a free operation.

        Args:
            prompt: The text or multimodal Prompt to tokenize

        Returns:
            list[int | None] — token IDs for text, None for each media embedding slot

        Raises:
            RuntimeError: If tokenization fails
        """

@final
class ChatCompletion:
    """
    OpenAI-shaped chat completion result.
    """
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def choices(self, /) -> list[ChatCompletionChoice]: ...
    @property
    def created(self, /) -> int: ...
    @property
    def id(self, /) -> str: ...
    def keys(self, /) -> list[str]: ...
    @property
    def model(self, /) -> str: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def object(self, /) -> str: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def usage(self, /) -> CompletionUsage: ...

@final
class ChatCompletionChoice:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def finish_reason(self, /) -> str: ...
    @property
    def index(self, /) -> int: ...
    def keys(self, /) -> list[str]: ...
    @property
    def message(self, /) -> ChatCompletionMessage: ...
    def model_dump(self, /) -> "dict": ...
    def to_dict(self, /) -> "dict": ...

@final
class ChatCompletionChunk:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def choices(self, /) -> list[ChatCompletionChunkChoice]: ...
    @property
    def created(self, /) -> int: ...
    @property
    def id(self, /) -> str: ...
    def keys(self, /) -> list[str]: ...
    @property
    def model(self, /) -> str: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def object(self, /) -> str: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def usage(self, /) -> CompletionUsage | None: ...

@final
class ChatCompletionChunkChoice:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def delta(self, /) -> ChatCompletionDelta: ...
    @property
    def finish_reason(self, /) -> str | None: ...
    @property
    def index(self, /) -> int: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    def to_dict(self, /) -> "dict": ...

@final
class ChatCompletionDelta:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def content(self, /) -> str | None: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def reasoning_content(self, /) -> str | None: ...
    @property
    def role(self, /) -> str | None: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def tool_calls(self, /) -> list[ChatCompletionToolCall]: ...

@final
class ChatCompletionFunction:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def arguments(self, /) -> str: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def name(self, /) -> str: ...
    def to_dict(self, /) -> "dict": ...

@final
class ChatCompletionMessage:
    """
    Assistant message returned by a chat completion.
    """
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def content(self, /) -> str | None: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def reasoning_content(self, /) -> str | None: ...
    @property
    def role(self, /) -> str: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def tool_calls(self, /) -> list[ChatCompletionToolCall]: ...

@final
class ChatCompletionStream:
    """
    A streaming OpenAI-shaped chat completion.
    """
    def __iter__(self, /) -> ChatCompletionStream: ...
    def __next__(self, /) -> ChatCompletionChunk: ...
    def completed(self, /) -> ChatCompletion: ...

@final
class ChatCompletionToolCall:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def function(self, /) -> ChatCompletionFunction: ...
    @property
    def id(self, /) -> str: ...
    @property
    def index(self, /) -> int: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    def to_dict(self, /) -> "dict": ...
    @property
    def type(self, /) -> str: ...

@final
class ChatCompletionsResource:
    """
    The `chat.completions` namespace on `NobodyWho`.
    """
    def create(
        self,
        /,
        *,
        model: "Model | os.PathLike | str",
        messages: "list[dict]",
        temperature: "float | None" = None,
        top_p: "float | None" = None,
        seed: "int | None" = None,
        template_variables: "dict[str, bool] | None" = None,
        tools: "list[Tool] | None" = None,
        thinking: "bool | None" = None,
        max_tokens: "int | None" = None,
        max_completion_tokens: "int | None" = None,
        stream: bool = False,
        n_ctx: int = 4096,
        n_threads: "int | None" = None,
        mtp: "MtpConfig | None" = None,
    ) -> "ChatCompletion | ChatCompletionStream":
        """
        Create a completion from the complete conversation supplied in `messages`.
        """

@final
class ChatResource:
    """
    The `chat` namespace on `NobodyWho`.
    """
    @property
    def completions(self, /) -> ChatCompletionsResource: ...

@final
class ChatStats:
    """
    Context usage statistics returned by `Chat.stats()` and `ChatAsync.stats()`.
    """
    def __repr__(self, /) -> str: ...
    @property
    def context_size(self, /) -> int:
        """
        The maximum number of tokens the context window can hold.
        """
    @property
    def context_used(self, /) -> int:
        """
        The number of tokens currently used in the context (KV cache position).
        """

@final
class CompletionUsage:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def completion_tokens(self, /) -> int: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def prompt_tokens(self, /) -> int: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def total_tokens(self, /) -> int: ...

@final
class ContextShiftOptions:
    """
    How a chat forgets old turns when its context is full. Pass an instance as the
    `context_shift` argument to `Chat`/`ChatAsync`, or to `set_context_shift`.
    A turn is a user message and everything up to the next one; system messages
    are always kept.
    """
    def __new__(
        cls,
        /,
        enabled: bool = True,
        keep_first_turns: int = 1,
        keep_last_turns: int = 2,
        target: "float | int | None" = None,
    ) -> ContextShiftOptions:
        """
        Create context shift options. Defaults mirror the core defaults.

        Args:
            enabled: Whether to shift at all. Defaults to True.
            keep_first_turns: Turns always kept at the start. Defaults to 1.
            keep_last_turns: Turns always kept at the end, at least 1. Defaults to 2.
            target: Size the history is shrunk to: a float in (0, 1) for a fraction
                of n_ctx, or an int for a number of tokens. Defaults to 0.5.
        """
    @property
    def enabled(self, /) -> bool:
        """
        `False` disables shifting, so a full context raises an error instead.
        """
    @enabled.setter
    def enabled(self, /, value: bool) -> None:
        """
        `False` disables shifting, so a full context raises an error instead.
        """
    @property
    def keep_first_turns(self, /) -> int:
        """
        Turns always kept at the start of the history.
        """
    @keep_first_turns.setter
    def keep_first_turns(self, /, value: int) -> None:
        """
        Turns always kept at the start of the history.
        """
    @property
    def keep_last_turns(self, /) -> int:
        """
        Turns always kept at the end of the history; at least 1.
        """
    @keep_last_turns.setter
    def keep_last_turns(self, /, value: int) -> None:
        """
        Turns always kept at the end of the history; at least 1.
        """
    @property
    def target(self, /) -> float | int:
        """
        Size the history is shrunk to: a float for a fraction of n_ctx, or an int
        for a number of tokens.
        """
    @target.setter
    def target(self, /, target: float | int) -> None:
        """
        Size the history is shrunk to: a float for a fraction of n_ctx, or an int
        for a number of tokens.
        """

@final
class CrossEncoder:
    """
    A `CrossEncoder` is a kind of encoder that is trained to compare similarity between two texts.
    It is particularly useful for searching a list of texts with a query, to find the closest one.
    `CrossEncoder` requires a model made specifically for cross-encoding.
    See `CrossEncoderAsync` for the async version of this class.
    """
    def __new__(
        cls, /, model: "Model | os.PathLike | str", n_ctx: int = 4096
    ) -> "CrossEncoder":
        """
        Create a new CrossEncoder for comparing text similarity.

        Args:
            model: A cross-encoder model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
            n_ctx: Context size (maximum sequence length). Defaults to 4096.

        Returns:
            A CrossEncoder instance

        Raises:
            RuntimeError: If the model cannot be loaded or the context cannot be created
        """
    def rank(self, /, query: str, documents: Sequence[str]) -> list[float]:
        """
        Compute similarity scores between a query and multiple documents. This method blocks.

        Args:
            query: The query text
            documents: List of documents to compare against the query

        Returns:
            List of similarity scores (higher = more similar). Scores are in the same order as documents.

        Raises:
            RuntimeError: If ranking fails
        """
    def rank_and_sort(
        self, /, query: str, documents: Sequence[str]
    ) -> list[tuple[str, float]]:
        """
        Rank documents by similarity to query and return them sorted. This method blocks.

        Args:
            query: The query text
            documents: List of documents to compare against the query

        Returns:
            List of (document, score) tuples sorted by descending similarity (most similar first).

        Raises:
            RuntimeError: If ranking fails
        """

@final
class CrossEncoderAsync:
    """
    This is the async version of `CrossEncoder`.
    See the docs for `CrossEncoder` for more details.
    """
    @staticmethod
    async def create(
        model: "Model | os.PathLike | str", n_ctx: int = 4096
    ) -> "CrossEncoderAsync":
        """
        Create a new async CrossEncoder for comparing text similarity.

        Args:
            model: A cross-encoder model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
            n_ctx: Context size (maximum sequence length). Defaults to 4096.

        Returns:
            A CrossEncoderAsync instance

        Raises:
            RuntimeError: If the model cannot be loaded or the context cannot be created
        """
    async def rank(self, /, query: str, documents: Sequence[str]) -> list[float]:
        """
        Compute similarity scores between a query and multiple documents asynchronously.

        Args:
            query: The query text
            documents: List of documents to compare against the query

        Returns:
            List of similarity scores (higher = more similar). Scores are in the same order as documents.

        Raises:
            RuntimeError: If ranking fails
        """
    async def rank_and_sort(
        self, /, query: str, documents: Sequence[str]
    ) -> list[tuple[str, float]]:
        """
        Rank documents by similarity to query and return them sorted asynchronously.

        Args:
            query: The query text
            documents: List of documents to compare against the query

        Returns:
            List of (document, score) tuples sorted by descending similarity (most similar first).

        Raises:
            RuntimeError: If ranking fails
        """

@final
class Decision:
    """
    Typed decisions over text or JSON. See `DecisionAsync` for async inference.
    """
    def __new__(
        cls, /, model: "Model | os.PathLike | str", n_ctx: int = 1024
    ) -> "Decision": ...
    def decide(self, /, *, state: "object", questions: "dict") -> "dict": ...

@final
class DecisionAsync:
    """
    Async version of `Decision`.
    """
    def __new__(
        cls, /, model: "Model | os.PathLike | str", n_ctx: int = 1024
    ) -> "DecisionAsync": ...
    async def decide(self, /, *, state: "object", questions: "dict") -> "dict": ...

@final
class Device:
    """
    A device for model selection: this one (`detect_device()`), or an idle one described for a
    what-if (`Device(...)`), with memory bandwidths from nobodywho's chip table.

    Args:
        ram_gib: Total RAM in GiB.
        accelerator: What runs the model: "metal" (Apple silicon), "discrete_gpu",
            "integrated_gpu" or "cpu".
        gpu_name: The GPU's name as llama.cpp reports it, e.g. "NVIDIA GeForce RTX 4060 Laptop GPU"
            or "Apple M4". Used to look up its memory bandwidth.
        cpu_name: The CPU's name, e.g. "AMD Ryzen AI 7 350". Used to look up the RAM's bandwidth.
        vram_gib: A discrete GPU's free VRAM in GiB. Ignored for other accelerators.
        gpu_memory_gib: For "metal" or "integrated_gpu", the RAM in GiB the GPU may use, e.g. Metal's
            `recommendedMaxWorkingSetSize` (`detect_device()` reads it). Without it, the model may
            use 80% of the RAM.
    """
    def __new__(
        cls,
        /,
        ram_gib: float,
        accelerator: str = "cpu",
        gpu_name: str | None = None,
        cpu_name: str = "unknown CPU",
        vram_gib: float = 0.0,
        gpu_memory_gib: float | None = None,
    ) -> Device: ...
    def __repr__(self, /) -> str: ...

@final
class Encoder:
    """
    `Encoder` will let you generate vector representations of text.
    It must be initialized with a model that specifically supports generating embeddings.
    A regular chat/text-generation model will not just work.
    Once initialized, call `.encode()` for one string or `.encode_batch()` for multiple strings.
    See `EncoderAsync` for the async version of this class.
    """
    def __new__(
        cls, /, model: "Model | os.PathLike | str", n_ctx: int = 4096
    ) -> "Encoder":
        """
        Create a new Encoder for generating text embeddings.

        Args:
            model: An embedding model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
            n_ctx: Context size (maximum sequence length). Defaults to 4096.

        Returns:
            An Encoder instance

        Raises:
            RuntimeError: If the model cannot be loaded or the context cannot be created
        """
    def encode(self, /, text: str) -> list[float]:
        """
        Generate an embedding vector for the given text. This method blocks until complete.

        Args:
            text: The text to encode

        Returns:
            A list of floats representing the embedding vector

        Raises:
            RuntimeError: If encoding fails
        """
    def encode_batch(self, /, texts: Sequence[str]) -> list[list[float]]:
        """
        Generate embedding vectors for multiple texts in input order. This method blocks until complete.

        Args:
            texts: The texts to encode

        Returns:
            One embedding vector per input text, in input order

        Raises:
            RuntimeError: If encoding fails
        """

@final
class EncoderAsync:
    """
    This is the async version of the `Encoder` class. See the docs on `Encoder` for more detail.
    """
    @staticmethod
    async def create(
        model: "Model | os.PathLike | str", n_ctx: int = 4096
    ) -> "EncoderAsync":
        """
        Create a new async Encoder for generating text embeddings.

        Args:
            model: An embedding model (Model instance, local path, `huggingface:` path, or `https://` URL to a GGUF file)
            n_ctx: Context size (maximum sequence length). Defaults to 4096.

        Returns:
            An EncoderAsync instance

        Raises:
            RuntimeError: If the model cannot be loaded or the context cannot be created
        """
    async def encode(self, /, text: str) -> list[float]:
        """
        Generate an embedding vector for the given text asynchronously.

        Args:
            text: The text to encode

        Returns:
            A list of floats representing the embedding vector

        Raises:
            RuntimeError: If encoding fails
        """
    async def encode_batch(self, /, texts: Sequence[str]) -> list[list[float]]:
        """
        Generate embedding vectors for multiple texts asynchronously.

        Args:
            texts: The texts to encode

        Returns:
            One embedding vector per input text, in input order

        Raises:
            RuntimeError: If encoding fails
        """

@final
class Image:
    """
    An `Image` prompt part, used to build multimodal `Prompt`s.

    Example:
        prompt = Prompt([Text("Describe this"), Image("./img.jpg")])
    """
    def __new__(cls, /, path: "os.PathLike | str") -> "Image": ...
    def __repr__(self, /) -> str: ...
    @property
    def path(self, /) -> str: ...

@final
class Model:
    """
    `Model` objects contain a GGUF model. It is primarily useful for sharing a single model instance
    between multiple `Chat`, `Encoder`, `CrossEncoder`, or `Decision` instances.
    Sharing is efficient because the underlying model data is reference-counted.
    There is no `ModelAsync` variant. A regular `Model` can be used with both `Chat` and `ChatAsync`.
    """
    def __new__(
        cls,
        /,
        model_path: "os.PathLike | str",
        use_gpu_if_available: bool = True,
        projection_model_path: "os.PathLike | str | None" = None,
        draft_model_path: "os.PathLike | str | None" = None,
        on_download_progress: "typing.Callable[[int, int], None] | None" = None,
    ) -> "Model":
        """
        Create a new Model from a GGUF file.

        Args:
            model_path: Local path, `huggingface:` path, `https://` URL, or `auto` for memory-based model selection. Remote models are downloaded and cached automatically.
            use_gpu_if_available: If True, attempts to use GPU acceleration. Defaults to True.
            projection_model_path: Path or URL to a multimodal projector file for vision models. Accepts the same formats as model_path. Defaults to None.
            draft_model_path: Path or URL to a compatible MTP draft-heads gguf (e.g. `mtp-gemma-4-E2B-it.gguf` for Gemma-4-E2B). Loading it lets subsequent Chats opt into MTP speculative decoding via `mtp=MtpConfig()` on `Chat(...)`. Adds around 5% to VRAM usage. For models that bundle MTP layers (e.g. Qwen3.5), pass the model file itself; it is only loaded once. Defaults to None.
            on_download_progress: Optional callable invoked during model downloads with `(downloaded_bytes, total_bytes)`. Not called for locally cached models. If a projection model is also downloaded, the callback fires for each download sequentially, so `total_bytes` resets between them. Defaults to None.

        Returns:
            A Model instance

        Raises:
            RuntimeError: If the model file cannot be loaded
        """
    @staticmethod
    async def load_model_async(
        model_path: "os.PathLike | str",
        use_gpu_if_available: bool = True,
        projection_model_path: "os.PathLike | str | None" = None,
        draft_model_path: "os.PathLike | str | None" = None,
        on_download_progress: "typing.Callable[[int, int], None] | None" = None,
    ) -> "Model":
        """
        Asynchronously load a model from a GGUF file.

        This static method loads a model asynchronously, which is useful for loading large models
        without blocking the async event loop. The blocking model load operation is offloaded to
        a background thread, allowing other async tasks to continue running.

        Args:
            model_path: Local path, `huggingface:` path, `https://` URL, or `auto` for memory-based model selection. Remote models are downloaded and cached automatically.
            use_gpu_if_available: If True, attempts to use GPU acceleration. Defaults to True.
            projection_model_path: Path or URL to a multimodal projector file for vision models. Accepts the same formats as model_path. Defaults to None.
            draft_model_path: Path or URL to a compatible MTP draft-heads gguf. See `Model.__init__` for details. Defaults to None.
            on_download_progress: Optional callable invoked during model downloads with `(downloaded_bytes, total_bytes)`. Not called for locally cached models. If a projection model is also downloaded, the callback fires for each download sequentially, so `total_bytes` resets between them. Defaults to None.

        Returns:
            A Model instance wrapped in an awaitable (async function returns a coroutine)

        Raises:
            RuntimeError: If the model file cannot be loaded
        """
    @property
    def max_ctx(self, /) -> int:
        """
        The maximum context size this model was trained with.
        """
    @property
    def source(self, /) -> str:
        """
        The identifier used to load this model.
        """

@final
class MtpConfig:
    """
    Tuning for MTP speculative decoding. Pass an instance as the `mtp`
    argument to `Chat`/`ChatAsync` to enable MTP; leave it `None` to disable.
    Requires the `Model` to have been loaded with a compatible `draft_model_path`.
    """
    def __new__(cls, /, k_max: int = 3, p_min: float = 0.0) -> MtpConfig:
        """
        Create an MTP config. Defaults mirror core `MtpConfig::default()`.

        Args:
            k_max: Max draft tokens proposed per speculative step. Defaults to 3.
            p_min: Minimum draft-token probability accepted. Defaults to 0.0.
        """
    @property
    def k_max(self, /) -> int:
        """
        Maximum draft tokens proposed per speculative step (llama.cpp n_max).
        """
    @k_max.setter
    def k_max(self, /, value: int) -> None:
        """
        Maximum draft tokens proposed per speculative step (llama.cpp n_max).
        """
    @property
    def p_min(self, /) -> float:
        """
        Minimum draft-token probability the drafter will propose (llama.cpp p_min).
        """
    @p_min.setter
    def p_min(self, /, value: float) -> None:
        """
        Minimum draft-token probability the drafter will propose (llama.cpp p_min).
        """

@final
class NobodyWho:
    """
    A stateless client for OpenAI-compatible local inference APIs.
    """
    def __new__(cls, /) -> NobodyWho: ...
    @property
    def chat(self, /) -> ChatResource: ...
    @property
    def responses(self, /) -> ResponsesResource: ...

@final
class Prompt:
    """
    A multimodal prompt consisting of interleaved `Text`, `Image`, and `Audio` parts.

    Example:
        prompt = Prompt([Text("Tell me what's in the image"), Image("./img.jpg")])
        prompt = Prompt.from_json({"role": "user", "content": "Hello"})
    """
    def __new__(cls, /, parts: "list[Text | Image | Audio]" = ...) -> "Prompt": ...
    @staticmethod
    def from_json(data: "object") -> "Prompt": ...

@final
class Response:
    """
    OpenAI Responses-shaped result.
    """
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def created_at(self, /) -> float: ...
    @property
    def error(self, /) -> str | None: ...
    @property
    def id(self, /) -> str: ...
    @property
    def incomplete_details(self, /) -> dict[str, str] | None: ...
    def keys(self, /) -> list[str]: ...
    @property
    def model(self, /) -> str: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def object(self, /) -> str: ...
    @property
    def output(self, /) -> list[ResponseOutputMessage]: ...
    @property
    def output_text(self, /) -> str:
        """
        All output text blocks concatenated in output order.
        """
    @property
    def status(self, /) -> str: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def usage(self, /) -> ResponseUsage: ...

@final
class ResponseOutputMessage:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def content(self, /) -> list[ResponseOutputText]: ...
    @property
    def id(self, /) -> str: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def role(self, /) -> str: ...
    @property
    def status(self, /) -> str: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def type(self, /) -> str: ...

@final
class ResponseOutputText:
    """
    A text block inside a Responses output message.
    """
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def annotations(self, /) -> list[dict[str, str]]: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def text(self, /) -> str: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def type(self, /) -> str: ...

@final
class ResponseStream:
    """
    A streaming Responses-style result.
    """
    def __iter__(self, /) -> ResponseStream: ...
    def __next__(self, /) -> ResponseStreamEvent: ...
    def completed(self, /) -> Response: ...

@final
class ResponseStreamEvent:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def delta(self, /) -> str | None: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def response(self, /) -> Response | None: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def type(self, /) -> str: ...

@final
class ResponseUsage:
    def __getitem__(self, key: str, /) -> builtins.object: ...
    def __len__(self, /) -> int: ...
    def __repr__(self, /) -> str: ...
    @property
    def input_tokens(self, /) -> int: ...
    def keys(self, /) -> list[str]: ...
    def model_dump(self, /) -> "dict": ...
    @property
    def output_tokens(self, /) -> int: ...
    def to_dict(self, /) -> "dict": ...
    @property
    def total_tokens(self, /) -> int: ...

@final
class ResponsesResource:
    """
    The `responses` namespace on `NobodyWho`.
    """
    def create(
        self,
        /,
        *,
        model: "Model | os.PathLike | str",
        input: "str | list[dict]",
        instructions: "str | None" = None,
        temperature: "float | None" = None,
        top_p: "float | None" = None,
        seed: "int | None" = None,
        template_variables: "dict[str, bool] | None" = None,
        tools: "list[Tool] | None" = None,
        thinking: "bool | None" = None,
        max_output_tokens: "int | None" = None,
        stream: bool = False,
        n_ctx: int = 4096,
        n_threads: "int | None" = None,
        mtp: "MtpConfig | None" = None,
    ) -> "Response | ResponseStream":
        """
        Create a response from the complete input supplied in `input`.
        """

@final
class SamplerBuilder:
    """
    `SamplerBuilder` is used to manually construct a sampler chain.
    A sampler chain consists of any number of probability-shifting steps, and a single sampling step.
    Probability-shifting steps are operations that transform the probability distribution of next
    tokens, as generated by the model. E.g. the top_k step will zero the probability of all tokens
    that aren't among the top K most probable (where K is some integer).
    A sampling step is a final step that selects a single token from the probability distribution
    that results from applying all of the probability-shifting steps in order.
    E.g. the `dist` sampling step selects a token with weighted randomness, and the
    `greedy` sampling step always selects the most probable.
    """
    def __new__(cls, /) -> SamplerBuilder:
        """
        Create a new SamplerBuilder to construct a custom sampler chain.
        """
    def constrain_with_grammar(self, /, grammar: str) -> SamplerBuilder:
        """
        Constrain output to a grammar, given as either Lark or GBNF.

        Args:
            grammar: Grammar string in Lark or GBNF syntax
        """
    def constrain_with_json_schema(self, /, schema: str | dict) -> SamplerBuilder:
        """
        Constrain output to a JSON schema.

        Constraining steps always run before the other shift steps, wherever you
        chain them: a grammar that runs after truncation can find none of the
        surviving candidates valid, which aborts generation.

        Args:
            schema: JSON schema as a dict or a JSON string
        """
    def constrain_with_regex(self, /, pattern: str) -> SamplerBuilder:
        """
        Constrain output to a regular expression.

        Args:
            pattern: Regular expression pattern
        """
    def dist(self, /) -> SamplerConfig:
        """
        Sample from the probability distribution (weighted random selection).

        Returns:
            A complete SamplerConfig ready to use
        """
    def dry(
        self,
        /,
        multiplier: float,
        base: float,
        allowed_length: int,
        penalty_last_n: int,
        seq_breakers: Sequence[str],
    ) -> SamplerBuilder:
        """
        DRY (Don't Repeat Yourself) sampler to reduce repetition.

        Args:
            multiplier: Penalty strength multiplier
            base: Base penalty value
            allowed_length: Maximum allowed repetition length
            penalty_last_n: Number of recent tokens to consider
            seq_breakers: List of strings that break repetition sequences
        """
    def dynamic_temperature(
        self, /, temperature: float, delta: float, exponent: float
    ) -> SamplerBuilder:
        """
        Apply dynamic temperature scaling (a.k.a. entropy) described in the paper
        <https://arxiv.org/abs/2309.02772>.

        Args:
            temperature: Temperature value (lower = more focused, higher = more random)
            delta: Dynamic temperature range. The final temperature will be in the range of `[temperature - delta; temperature + delta]`.
            exponent: Temperature is calculated as `entropy^exponent` (bounded by the range above)
        """
    def greedy(self, /) -> SamplerConfig:
        """
        Always select the most probable token (deterministic).

        Returns:
            A complete SamplerConfig ready to use
        """
    def json(self, /) -> SamplerBuilder:
        """
        Constrain output to a JSON object of any shape. For schema-validated
        JSON, use `constrain_with_json_schema()` instead.
        """
    def logit_bias(self, /, biases: dict[int, float]) -> SamplerBuilder:
        """
        Modify the likelihood of specific tokens.

        Args:
            biases: Mapping from token ID to its bias.
            The bias modifies the likelihood of the token being selected
            (`>0.0` means higher probability of the token being selected).
            Use `-Infinity` to ban a token.
        """
    def min_p(self, /, min_p: float, min_keep: int) -> SamplerBuilder:
        """
        Keep tokens with probability above min_p * (probability of most likely token).

        Args:
            min_p: Minimum relative probability threshold (0.0 to 1.0). Typical: 0.05-0.1.
            min_keep: Minimum number of tokens to always keep
        """
    def mirostat_v1(self, /, tau: float, eta: float, m: int) -> SamplerConfig:
        """
        Use Mirostat v1 algorithm for perplexity-controlled sampling.
        Mirostat dynamically adjusts sampling to maintain a target "surprise" level,
        producing more coherent output than fixed temperature. Good for long-form generation.

        Args:
            tau: Target perplexity/surprise value (typically 3.0-5.0; lower = more focused)
            eta: Learning rate for perplexity adjustment (typically 0.1)
            m: Number of candidates to consider (typically 100)

        Returns:
            A complete SamplerConfig ready to use
        """
    def mirostat_v2(self, /, tau: float, eta: float) -> SamplerConfig:
        """
        Use Mirostat v2 algorithm for perplexity-controlled sampling.
        Mirostat v2 is a simplified version of Mirostat that's often preferred.
        It dynamically adjusts sampling to maintain a target "surprise" level.

        Args:
            tau: Target perplexity/surprise value (typically 3.0-5.0; lower = more focused)
            eta: Learning rate for perplexity adjustment (typically 0.1)

        Returns:
            A complete SamplerConfig ready to use
        """
    def penalties(
        self,
        /,
        penalty_last_n: int,
        penalty_repeat: float,
        penalty_freq: float,
        penalty_present: float,
    ) -> SamplerBuilder:
        """
        Apply repetition penalties to discourage repeated tokens.

        Args:
            penalty_last_n: Number of recent tokens to penalize (0 = disable)
            penalty_repeat: Base repetition penalty (1.0 = no penalty, >1.0 = penalize)
            penalty_freq: Frequency penalty based on token occurrence count
            penalty_present: Presence penalty for any token that appeared before
        """
    def seed(self, /, seed: int) -> SamplerBuilder:
        """
        Set the RNG seed used by random samplers (`dist`, `mirostat_v1`, `mirostat_v2`, `xtc`).
        `greedy` ignores it. If unset, a default seed is used.
        """
    def temperature(self, /, temperature: float) -> SamplerBuilder:
        """
        Apply temperature scaling to the probability distribution.

        Args:
            temperature: Temperature value (0.0 = deterministic, 1.0 = unchanged, >1.0 = more random)
        """
    def top_k(self, /, top_k: int) -> SamplerBuilder:
        """
        Keep only the top K most probable tokens. Typical values: 40-50.

        Args:
            top_k: Number of top tokens to keep
        """
    def top_n_sigma(self, /, n: float) -> SamplerBuilder:
        """
        Top-nσ sampling as described in academic paper "Top-nσ: Not All Logits Are You Need"
        <https://arxiv.org/pdf/2411.07641>

        Args:
            n: Number of standard deviations from the mean to include in sampling.
        """
    def top_p(self, /, top_p: float, min_keep: int) -> SamplerBuilder:
        """
        Keep tokens whose cumulative probability is below top_p. Typical values: 0.9-0.95.

        Args:
            top_p: Cumulative probability threshold (0.0 to 1.0)
            min_keep: Minimum number of tokens to always keep
        """
    def typical_p(self, /, typ_p: float, min_keep: int) -> SamplerBuilder:
        """
        Typical sampling: keeps tokens close to expected information content.

        Args:
            typ_p: Typical probability mass (0.0 to 1.0). Typical: 0.9.
            min_keep: Minimum number of tokens to always keep
        """
    def xtc(
        self, /, xtc_probability: float, xtc_threshold: float, min_keep: int
    ) -> SamplerBuilder:
        """
        XTC (eXclude Top Choices) sampler that probabilistically excludes high-probability tokens.
        This can increase output diversity by sometimes forcing the model to pick less obvious tokens.

        Args:
            xtc_probability: Probability of applying XTC on each token (0.0 to 1.0)
            xtc_threshold: Tokens with probability above this threshold may be excluded (0.0 to 1.0)
            min_keep: Minimum number of tokens to always keep (prevents excluding all tokens)
        """

@final
class SamplerConfig:
    """
    `SamplerConfig` contains the configuration for a token sampler. The mechanism by which
    NobodyWho will sample a token from the probability distribution, to include in the
    generation result.
    A `SamplerConfig` can be constructed either using a preset function from the `SamplerPresets`
    class, or by manually constructing a sampler chain using the `SamplerBuilder` class.
    `SamplerConfig` supports serialization to/from JSON via `to_json()` and `from_json()`.
    """
    def __repr__(self, /) -> str: ...
    @staticmethod
    def from_json(json_str: str) -> SamplerConfig:
        """
        Deserialize a sampler configuration from a JSON string.

        Args:
            json_str: A JSON string representing a sampler configuration

        Returns:
            A SamplerConfig instance

        Raises:
            ValueError: If the JSON is invalid or doesn't represent a valid sampler configuration
        """
    def to_json(self, /) -> str:
        """
        Serialize the sampler configuration to a JSON string.

        Returns:
            A JSON string representing this sampler configuration

        Raises:
            RuntimeError: If serialization fails
        """

@final
class SamplerPresets:
    """
    `SamplerPresets` is a static class which contains a bunch of functions to easily create a
    `SamplerConfig` from some pre-defined sampler chain.
    E.g. `SamplerPresets.temperature(0.8)` will return a `SamplerConfig` with temperature=0.8.

    Every preset builds on `SamplerPresets.default()` and adds its own step on top, replacing
    the default step of the same kind if there is one. `greedy()` is the exception: it always
    picks the most probable token, so it needs no steps.
    """
    @staticmethod
    def constrain_with_grammar(grammar: str) -> SamplerConfig:
        """
        Create a sampler that constrains output using a Lark grammar via llguidance.

        Args:
            grammar: Lark grammar string
        """
    @staticmethod
    def constrain_with_json_schema(schema: str | dict) -> SamplerConfig:
        """
        Create a sampler that constrains output to a JSON schema via llguidance.

        Args:
            schema: JSON schema as a dict or a JSON string
        """
    @staticmethod
    def constrain_with_regex(pattern: str) -> SamplerConfig:
        """
        Create a sampler that constrains output to a regular expression via llguidance.

        Args:
            pattern: Regular expression pattern
        """
    @staticmethod
    def default() -> SamplerConfig:
        """
        Get the default sampler configuration.
        """
    @staticmethod
    def dry() -> SamplerConfig:
        """
        Create a DRY sampler preset to reduce repetition.
        """
    @staticmethod
    def greedy() -> SamplerConfig:
        """
        Create a greedy sampler (always picks most probable token).
        """
    @staticmethod
    def json() -> SamplerConfig:
        """
        Create a sampler that constrains output to a JSON object of any shape.

        For schema-validated JSON, use `constrain_with_json_schema()` instead.
        """
    @staticmethod
    def temperature(temperature: float) -> SamplerConfig:
        """
        Create a sampler with temperature scaling.

        Args:
            temperature: Temperature value (lower = more focused, higher = more random)
        """
    @staticmethod
    def top_k(top_k: int) -> SamplerConfig:
        """
        Create a sampler with the default steps, but top-k overridden.

        Args:
            top_k: Number of top tokens to keep
        """
    @staticmethod
    def top_p(top_p: float) -> SamplerConfig:
        """
        Create a sampler with the default steps, but nucleus (top-p) overridden.

        Args:
            top_p: Cumulative probability threshold (0.0 to 1.0)
        """

@final
class Selection:
    """
    The model `pick_model` selected, with what decided it.
    """
    def __repr__(self, /) -> str: ...
    def load(
        self, /, on_download_progress: "typing.Callable[[int, int], None] | None" = None
    ) -> "Model":
        """
        Load the selected model (downloading it on first use), with room on the GPU for `n_ctx`.
        """
    @property
    def memory_gib(self, /) -> float:
        """
        Memory at `min_ctx`, in GiB.
        """
    @property
    def model_path(self, /) -> str:
        """
        Pass this to `Model(...)`; it is downloaded on first use.
        """
    @property
    def n_ctx(self, /) -> int:
        """
        The context size to create chats with: what the memory budget holds, up to `max_ctx` and
        the model's trained length.
        """
    @property
    def name(self, /) -> str:
        """
        The candidate's name, e.g. "Qwen3.5-9B-Q4_K_M".
        """
    @property
    def placement(self, /) -> str:
        """
        Where the model runs, e.g. "on the GPU, 5.6 GiB of it in RAM".
        """
    @property
    def predicted_decode_tok_s(self, /) -> float: ...
    @property
    def quality(self, /) -> float:
        """
        nobodywho's quality score, 0-100.
        """
    @property
    def reason(self, /) -> str:
        """
        Why this model: the budget, the prediction, and the smarter models that were rejected.
        """
    @property
    def speed_guessed(self, /) -> bool:
        """
        The prediction uses a default bandwidth, because a chip isn't in nobodywho's table.
        """
    @property
    def use_gpu(self, /) -> bool:
        """
        Whether the pick may use the GPU; `load()` does the same.
        """
    @property
    def vram_reserve_bytes(self, /) -> int:
        """
        VRAM `load()` leaves free, beyond its usual margin.
        """

@final
class SpeechToText:
    """
    `SpeechToText` transcribes speech to text using a Whisper ONNX model.

    `source` is a HuggingFace repo (`hf://owner/repo`, e.g.
    `"hf://onnx-community/whisper-base"`) or a local directory path. `language`
    is an ISO 639-1 code (e.g. `"en"`); omit or pass `None` to auto-detect.
    `quantization` selects the ONNX precision variant to download and load: one
    of `"default"`, `"fp16"`, `"int8"`, `"uint8"`, `"bnb4"`, `"q4"`,
    `"q4f16"`, `"quantized"`; omit or pass `None` to use `"default"`.

    Example::

        stt = nobodywho.SpeechToText("hf://onnx-community/whisper-base")
        text = stt.transcribe_file("recording.mp3").completed()

        # Or stream tokens:
        for piece in stt.transcribe_file("recording.mp3"):
            print(piece, end="", flush=True)
    """
    def __new__(
        cls,
        /,
        source: str,
        language: str | None = None,
        quantization: str | None = None,
    ) -> SpeechToText: ...
    @staticmethod
    async def load(
        source: str, language: str | None = None, quantization: str | None = None
    ) -> SpeechToText:
        """
        Asynchronously load an SpeechToText model.

        This static method loads the model asynchronously, which is useful for loading large models
        without blocking the async event loop. The blocking model load operation is offloaded to
        a background thread, allowing other async tasks to continue running.

        Args:
            source: HuggingFace repo (`hf://owner/repo`) or a local directory path.
            language: ISO 639-1 code (e.g. `"en"`); omit or pass `None` to auto-detect.
            quantization: ONNX precision variant to download and load: one of
                `"default"`, `"fp16"`, `"int8"`, `"uint8"`, `"bnb4"`, `"q4"`, `"q4f16"`, `"quantized"`;
                omit or pass `None` to use `"default"`.

        Returns:
            An SpeechToText instance wrapped in an awaitable (async function returns a coroutine)

        Raises:
            RuntimeError: If the model cannot be loaded
        """
    def transcribe_file(self, /, path: str) -> TokenStream:
        """
        Transcribe an audio file (WAV / MP3). Returns a `TokenStream`.
        """
    def transcribe_pcm(
        self, /, samples: Sequence[int], sample_rate: int
    ) -> TokenStream:
        """
        Transcribe raw i16 PCM samples from a microphone. Returns a `TokenStream`.
        """

@final
class SpeechToTextAsync:
    """
    `SpeechToTextAsync` is the async variant of `SpeechToText`.
    """
    def __new__(
        cls,
        /,
        source: str,
        language: str | None = None,
        quantization: str | None = None,
    ) -> SpeechToTextAsync: ...
    @staticmethod
    async def load(
        source: str, language: str | None = None, quantization: str | None = None
    ) -> SpeechToTextAsync:
        """
        Asynchronously load an SpeechToText model.

        This static method loads the model asynchronously, which is useful for loading large models
        without blocking the async event loop. The blocking model load operation is offloaded to
        a background thread, allowing other async tasks to continue running.

        Args:
            source: HuggingFace repo (`hf://owner/repo`) or a local directory path.
            language: ISO 639-1 code (e.g. `"en"`); omit or pass `None` to auto-detect.
            quantization: ONNX precision variant to download and load: one of
                `"default"`, `"fp16"`, `"int8"`, `"uint8"`, `"bnb4"`, `"q4"`, `"q4f16"`, `"quantized"`;
                omit or pass `None` to use `"default"`.

        Returns:
            An SpeechToTextAsync instance wrapped in an awaitable (async function returns a coroutine)

        Raises:
            RuntimeError: If the model cannot be loaded
        """
    def transcribe_file(self, /, path: str) -> TokenStreamAsync: ...
    def transcribe_pcm(
        self, /, samples: Sequence[int], sample_rate: int
    ) -> TokenStreamAsync: ...

@final
class Text:
    """
    A `Text` prompt part, used to build multimodal `Prompt`s.

    Example:
        prompt = Prompt([Text("Describe this"), Image("./img.jpg")])
    """
    def __new__(cls, /, text: str) -> Text: ...
    def __repr__(self, /) -> str: ...
    @property
    def text(self, /) -> str: ...

@final
class TextToSpeech:
    """
    `TextToSpeech` synthesizes speech to WAV bytes.
    """
    def __new__(
        cls,
        /,
        source: "os.PathLike | str",
        architecture: "typing.Literal['kokoro', 'pocket-tts', 'supertonic'] | None" = None,
        voice: str | None = None,
        language: str | None = None,
        speed: float | None = None,
        steps: int | None = None,
        silence_duration: float | None = None,
        precision: str | None = None,
        temperature: float | None = None,
        huggingface_token: str | None = None,
        device: "typing.Literal['auto', 'cpu', 'cuda']" = "auto",
    ) -> "TextToSpeech":
        """
        Create a TextToSpeech synthesizer.

        Args:
            source: Local model directory or HuggingFace repo (`hf://owner/repo`).
            architecture: "kokoro", "pocket-tts", or "supertonic". Required for local or unknown sources.
                Sources containing an architecture name infer it when omitted.
            voice: Voice name. Architecture default is used when omitted.
            language: Language code. Architecture default is used when omitted.
            speed: Speaking speed. Architecture default is used when omitted.
            steps: Supertonic denoising steps or Pocket TTS LSD steps.
            silence_duration: Supertonic silence between chunks in seconds.
            precision: Pocket TTS precision: "int8" or "fp32".
            temperature: Pocket TTS generation temperature.
            huggingface_token: Pocket TTS voice-state access token. Uses `HF_TOKEN` when omitted.
            device: "auto", "cpu", or "cuda". Defaults to "auto".
        """
    def synthesize(self, /, text: str) -> bytes:
        """
        Synthesize text and return WAV bytes.
        """
    async def synthesize_async(self, /, text: str) -> bytes:
        """
        Synthesize text asynchronously and return WAV bytes.
        """

@final
class TokenStream:
    """
    `TokenStream` represents an in-progress text completion. It is the return value of `Chat.ask`.
    You can iterate over the tokens in a `TokenStream` using the normal python iterator protocol,
    or by explicitly calling the `.next_token()` method.
    If you want to wait for the entire response to be generated, you can call `.completed()`.
    Also see `TokenStreamAsync`, for an async version of this class.
    """
    def __iter__(self, /) -> TokenStream: ...
    def __next__(self, /) -> str: ...
    def completed(self, /) -> str: ...
    def next_token(self, /) -> str | None: ...

@final
class TokenStreamAsync:
    """
    `TokenStreamAsync` is the async variant of `TokenStream`.
    Supports `await stream.next_token()`, `await stream.completed()`, and `async for token in stream`.
    """
    def __aiter__(self, /) -> TokenStreamAsync: ...
    def __anext__(self, /) -> typing.Awaitable[str]: ...
    async def completed(self, /) -> str: ...
    async def next_token(self, /) -> str | None: ...

@final
class Tool(typing.Generic[T]):
    """
    A `Tool` is a wrapped python function, that can be passed as a tool for the model to call.
    `Tool`s are constructed using the `@tool` decorator.
    """
    def __call__(self, /, *args, **kwargs) -> "T": ...

@final
class VoiceActivityDetection:
    """
    `VoiceActivityDetection` detects speech start/end from streaming, live audio using Silero VAD.

    `source` is a HuggingFace repo (`hf://owner/repo`) or local directory path
    for the Silero VAD ONNX model; omit or pass `None` to use the default
    (`hf://onnx-community/silero-vad`). `sample_rate` is the rate of the
    buffers you'll pass to `push` — anything other than 16kHz is resampled
    internally.

    Example::

        from nobodywho import VoiceActivityDetection, VoiceActivityDetectionEvent

        vad = VoiceActivityDetection(sample_rate=16000)
        for chunk in mic_chunks():
            if vad.push(chunk) == VoiceActivityDetectionEvent.SpeechEnded:
                audio = vad.finish()
                break
    """
    def __new__(
        cls,
        /,
        source: str | None = None,
        sample_rate: int = 16000,
        threshold: float | None = None,
        min_silence_duration_ms: int | None = None,
        min_speech_duration_ms: int | None = None,
        preroll_duration_ms: int | None = None,
    ) -> VoiceActivityDetection: ...
    def finish(self, /) -> list[int]:
        """
        Return the current turn's captured audio (from the confirmed
        `VoiceActivityDetectionEvent.SpeechStarted`, including a small pre-roll, through to
        `VoiceActivityDetectionEvent.SpeechEnded`) and reset internal state for the next turn.
        Empty if speech was never confirmed.
        """
    def push(self, /, chunk: Sequence[int]) -> VoiceActivityDetectionEvent:
        """
        Feed the newest chunk of audio (not the whole accumulated buffer —
        `VoiceActivityDetection` tracks the current turn internally). Always
        returns the current confirmed state: `Speech`/`Silence` if unchanged
        since the last call, or `SpeechStarted`/`SpeechEnded` on the call that
        confirmed the transition.
        """
    def segment(self, /, samples: Sequence[int]) -> list[list[int]]:
        """
        Detect every speech segment in a complete audio buffer, returning
        each segment's audio (with a short pre-roll) in order. Unlike `push`,
        correctly finds every segment regardless of buffer size — use this
        for offline/batch processing instead of live streaming.

        Example::

            for audio in vad.segment(full_recording):
                transcribe(audio)
        """

@final
class VoiceActivityDetectionEvent:
    """
    `VoiceActivityDetection.push` always returns one of these: `Speech`/`Silence`
    for the confirmed state when unchanged since the last call, or
    `SpeechStarted`/`SpeechEnded` on the call that confirmed the transition.
    """

    Silence: Final[VoiceActivityDetectionEvent]
    Speech: Final[VoiceActivityDetectionEvent]
    SpeechEnded: Final[VoiceActivityDetectionEvent]
    SpeechStarted: Final[VoiceActivityDetectionEvent]
    def __eq__(self, value: object, /) -> bool: ...
    def __int__(self, /) -> int: ...
    def __ne__(self, value: object, /) -> bool: ...
    def __repr__(self, /) -> str: ...

def bash_tool(max_commands: int | None = None) -> Tool:
    """
    Create a bash interpreter tool that the LLM can use to run bash snippets.

    Args:
        max_commands: Maximum number of commands the snippet may execute. Defaults to no limit.

    Returns:
        A Tool instance ready to pass to Chat or ChatAsync.
    """

def cleanup_logging() -> None: ...
def cosine_similarity(a: Sequence[float], b: Sequence[float]) -> float:
    """
    Compute the cosine similarity between two vectors.
    Particularly useful for comparing vectors from an Encoder.

    Args:
        a: First vector
        b: Second vector (must have the same length as a)

    Returns:
        Similarity score between 0.0 and 1.0 (higher means more similar)

    Raises:
        ValueError: If vectors have different lengths
    """

def detect_device(use_gpu: bool = True) -> "Device":
    """
    Detect this device as model selection sees it.
    """

def download_model(
    model_path: str | PathLike[str],
    headers: dict[str, str] | None = None,
    on_download_progress: "typing.Callable[[int, int], None] | None" = None,
) -> Path:
    """
    Download a model from a remote URL or HuggingFace path and return the local path.

    This is useful when you need to pass custom headers (e.g. for authentication).
    For unauthenticated downloads, you can pass the path directly to `Chat` or `Model`.

    Args:
        model_path: Path or URL to a GGUF model file. Accepts a local file path, a `huggingface:` path, or an `https://` URL.
        headers: Optional dict of HTTP headers to include in the download request (e.g. `{"Authorization": "Bearer hf_..."}`).
        on_download_progress: Optional callable invoked during downloads with `(downloaded_bytes, total_bytes)`.

    Returns:
        Local path to the downloaded model file, which can be passed to `Model` or `Chat`.

    Raises:
        RuntimeError: If the download fails
    """

def get_cached_models() -> list[tuple[str, int]]:
    """
    Returns every cached .gguf model paired with its byte size.

    Returns:
        list[tuple[str, int]]: each entry is (absolute path, size in bytes).

    Raises:
        RuntimeError: If the cache directory cannot be read
    """

def pick_model(
    min_decode_tok_s: float = 20.0,
    min_ctx: int = 4096,
    max_ctx: int | None = ...,
    reserve_bytes: int | None = None,
    vram_reserve_bytes: int = 0,
    use_gpu: bool = True,
    device: Device | None = None,
) -> "Selection":
    """
    Pick a model for this device (or for `device`): among those that fit the memory budget at
    `min_ctx` and are predicted to decode at least `min_decode_tok_s`, the fastest of those within
    2 quality points (our scores' noise) of the smartest.

    The RAM budget counts from the device's total RAM, not from what is free right now, so on a
    desktop the pick doesn't change with what else is open. A discrete GPU's free VRAM comes on
    top. The context grows into what is left of the memory the model is in (RAM only up to what
    is free now). A model that spills from VRAM to RAM grows its context while it keeps 90% of
    its speed at `min_ctx` (and the floor). The predicted speed is with the offload fitted for
    that context, for a short conversation.

    Args:
        min_decode_tok_s: Decode speed the model must reach, in tokens per second.
        min_ctx: The smallest context the app works with. The rest of the budget grows it.
        max_ctx: The largest context to plan for, by default 32768: the cache is allocated when
            a chat is created, and longer contexts are slow to fill. None for the model's trained
            length. At least `min_ctx`.
        reserve_bytes: RAM to leave for the OS and other apps; the device's own limit (on a Mac,
            Metal's working-set limit) still applies. By default that limit alone, or without one
            a fifth of the RAM.
        vram_reserve_bytes: VRAM to leave free on a discrete GPU, e.g. for a game's rendering,
            beyond the 0.5 GiB per GPU loading keeps. `selection.load()` keeps it too.
        use_gpu: Pick and load for the GPU. Defaults to True. With `device`, it only affects loading.
        device: A `Device` to pick for instead of this one (a what-if).

    Returns:
        A `Selection`. Load it with `selection.load()`, and create chats with
        `n_ctx=selection.n_ctx`.

    Raises:
        RuntimeError: If no model meets the constraints; the message says why each was rejected.
        ValueError: If a constraint is invalid.
    """

def python_tool(
    max_duration: int | None = None,
    max_memory: int | None = None,
    max_recursion_depth: int | None = None,
) -> Tool:
    """
    Create a built-in tool that lets the LLM run sandboxed Python code.

    The model can call this tool to execute self-contained Python snippets via the Monty
    interpreter. No filesystem, network, or environment variable access is allowed unless
    explicitly passed as a hardcoded value.

    Args:
        max_duration: Maximum wall-clock seconds the snippet may run. Defaults to no limit.
        max_memory:   Maximum bytes of memory the snippet may allocate. Defaults to no limit.
        max_recursion_depth: Maximum call-stack depth. Defaults to no limit.

    Returns:
        A Tool instance ready to pass to Chat or ChatAsync.
    """

def tool(
    description: "str", params: "dict[str, str] | None" = None
) -> "typing.Callable[[typing.Callable[..., T]], Tool[T]]":
    """
    Decorator to convert a Python function into a Chat-compatible Tool instance.

    The decorated function will be callable by the model during chat. The model sees the
    function's name, description, and parameter types/descriptions to decide when to call it.

    Both synchronous and asynchronous functions are supported. Async functions are executed
    synchronously when called by the model.

    Args:
        description: A description of what the tool does (shown to the model)
        params: Optional dict mapping parameter names to their descriptions (shown to the model)

    Returns:
        A decorator that transforms a function into a Tool instance

    Examples:
        @tool("Get the current weather for a city", params={"city": "The city name"})
        def get_weather(city: str) -> str:
            return f"Weather in {city}: sunny"

        @tool("Fetch data from a URL", params={"url": "The URL to fetch"})
        async def fetch_url(url: str) -> str:
            import aiohttp
            async with aiohttp.ClientSession() as session:
                async with session.get(url) as response:
                    return await response.text()

    Note:
        All function parameters must have type hints. The function should return a string.
        Async functions (defined with 'async def') are automatically detected and handled.
    """
