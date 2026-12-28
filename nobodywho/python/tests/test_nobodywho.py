import os

import nobodywho
import pytest
import json
import logging

logging.addLevelName(5, "TRACE")


@pytest.fixture(scope="module")
def model():
    model_path = os.environ.get("TEST_MODEL")
    if not model_path:
        raise ValueError("TEST_MODEL environment variable is not set")

    return nobodywho.Model(model_path)


def test_model_name(model):
    assert model.name
    assert model.name != model.source


@pytest.fixture
def chat(model):
    return nobodywho.Chat(
        model,
        system_prompt="You are a helpful assistant",
        template_variables={"enable_thinking": False},
    )


@pytest.fixture
def client():
    return nobodywho.NobodyWho()


@pytest.fixture
def chat_async(model):
    return nobodywho.ChatAsync(
        model,
        system_prompt="You are a helpful assistant",
        template_variables={"enable_thinking": False},
    )


@pytest.mark.asyncio
async def test_async_model_loading():
    """Test async model loading"""
    model_path = os.environ.get("TEST_MODEL")
    if not model_path:
        raise ValueError("TEST_MODEL environment variable is not set")
    _model = await nobodywho.Model.load_model_async(model_path)
    assert isinstance(_model, nobodywho.Model)


@pytest.mark.asyncio
async def test_async_streaming(chat_async):
    """Test async streaming from demo_async.py"""
    prompt: str = "What is the capital of Denmark?"
    token_stream: nobodywho.TokenStreamAsync = await chat_async.ask(prompt)

    tokens = []
    while token := await token_stream.next_token():
        tokens.append(token)

    response = "".join(tokens)
    assert len(response) > 0
    assert "copenhagen" in response.lower()


@pytest.mark.asyncio
async def test_async_completed(chat_async):
    """Test async complete from demo_async.py"""
    response_stream: nobodywho.TokenStreamAsync = await chat_async.ask(
        "What is the capital of Denmark?"
    )
    response: str = await response_stream.completed()

    assert len(response) > 0
    assert "copenhagen" in response.lower()


@pytest.mark.asyncio
async def test_async_iterator(chat_async):
    """Test async complete from demo_async.py"""
    response_stream: nobodywho.TokenStreamAsync = await chat_async.ask(
        "What is the capital of Denmark?"
    )
    assert isinstance(response_stream, nobodywho.TokenStreamAsync)
    response = ""
    async for token in response_stream:
        assert isinstance(token, str)
        response += token
    assert "copenhagen" in response.lower()


def test_blocking_completed(chat):
    response_stream = chat.ask("What is the capital of Denmark?")
    response: str = response_stream.completed()
    assert "copenhagen" in response.lower()


@pytest.mark.asyncio
async def test_multiple_prompts(chat_async):
    """Test multiple sequential prompts like the demo loop"""
    prompts = ["Hello", "What is 2+2?", "Goodbye"]

    for prompt in prompts:
        response_stream: nobodywho.TokenStreamAsync = await chat_async.ask(prompt)
        response = await response_stream.completed()
        assert len(response) > 0


def test_sync_iterator(chat):
    response_stream = chat.ask("What is the capital of Denmark?")
    response_str: str = ""
    for token in response_stream:
        response_str += token
        assert isinstance(token, str)
        assert len(token) > 0
    assert "copenhagen" in response_str.lower()


# Encoder tests
@pytest.fixture(scope="module")
def encoder_model():
    model_path = os.environ.get("TEST_EMBEDDINGS_MODEL")
    if not model_path:
        raise ValueError("TEST_EMBEDDINGS_MODEL environment variable is not set")

    return nobodywho.Model(model_path, use_gpu_if_available=False)


@pytest.fixture
def encoder(encoder_model):
    if not encoder_model:
        raise ValueError("Embeddings model is not set")
    return nobodywho.Encoder(encoder_model, n_ctx=1024)


def test_encoder_sync(encoder):
    """Test that encoder can generate embeddings using sync API"""
    embedding = encoder.encode("Test text for embedding.")

    assert isinstance(embedding, list), "Embedding should be a list"
    assert len(embedding) > 0, "Embedding should not be empty"
    assert all(isinstance(x, float) for x in embedding), (
        "All embedding values should be floats"
    )


def test_encoder_batch_sync(encoder):
    texts = ["Copenhagen is in Denmark.", "Berlin is in Germany."]
    individual = [encoder.encode(text) for text in texts]
    batched = encoder.encode_batch(texts)

    assert len(batched) == len(texts)
    for expected, actual in zip(individual, batched, strict=True):
        assert actual == pytest.approx(expected, abs=1e-5)


@pytest.mark.asyncio
async def test_encoder_async(encoder_model):
    """Test that encoder can generate embeddings using async API"""
    encoder_async = await nobodywho.EncoderAsync.create(encoder_model, n_ctx=1024)

    embedding = await encoder_async.encode("Test text for embedding.")

    assert isinstance(embedding, list), "Embedding should be a list"
    assert len(embedding) > 0, "Embedding should not be empty"
    assert all(isinstance(x, float) for x in embedding), (
        "All embedding values should be floats"
    )


@pytest.mark.asyncio
async def test_encoder_batch_async(encoder_model):
    encoder = await nobodywho.EncoderAsync.create(encoder_model, n_ctx=1024)
    texts = ["Copenhagen is in Denmark.", "Berlin is in Germany."]
    individual = [await encoder.encode(text) for text in texts]
    batched = await encoder.encode_batch(texts)

    assert len(batched) == len(texts)
    for expected, actual in zip(individual, batched, strict=True):
        assert actual == pytest.approx(expected, abs=1e-5)


def test_cosine_similarity():
    """Test that cosine similarity function works"""
    vec1 = [1.0, 2.0, 3.0]
    vec2 = [4.0, 5.0, 6.0]

    similarity = nobodywho.cosine_similarity(vec1, vec2)
    assert isinstance(similarity, float), "Cosine similarity should return a float"

    # Test self-similarity
    self_sim = nobodywho.cosine_similarity(vec1, vec1)
    assert abs(self_sim - 1.0) < 0.001, "Self-similarity should be close to 1.0"


def test_cosine_similarity_error():
    """Test cosine similarity with mismatched vector lengths"""
    vec1 = [1.0, 2.0]
    vec2 = [1.0, 2.0, 3.0]

    with pytest.raises(ValueError):
        nobodywho.cosine_similarity(vec1, vec2)


# CrossEncoder tests
@pytest.fixture(scope="module")
def crossencoder_model():
    model_path = os.environ.get("TEST_CROSSENCODER_MODEL")
    if not model_path:
        raise ValueError("TEST_CROSSENCODER_MODEL environment variable is not set")

    return nobodywho.Model(model_path, use_gpu_if_available=False)


@pytest.fixture
def crossencoder(crossencoder_model):
    return nobodywho.CrossEncoder(crossencoder_model, n_ctx=4096)


def test_crossencoder_rank_sync(crossencoder):
    """Test that cross-encoder ranking works with sync API"""
    query = "What is the capital of France?"
    documents = [
        "Paris is the capital of France.",
        "Berlin is the capital of Germany.",
        "The weather is nice today.",
    ]

    scores = crossencoder.rank(query, documents)

    assert isinstance(scores, list), "Scores should be a list"
    assert len(scores) == len(documents), "Should return one score per document"
    assert all(isinstance(x, float) for x in scores), "All scores should be floats"


@pytest.mark.asyncio
async def test_crossencoder_rank_async(crossencoder_model):
    crossencoder_async = await nobodywho.CrossEncoderAsync.create(
        crossencoder_model, n_ctx=4096
    )

    query = "What is the capital of France?"
    documents = ["Paris is the capital of France.", "Berlin is the capital of Germany."]

    scores = await crossencoder_async.rank(query, documents)

    assert isinstance(scores, list), "Scores should be a list"
    assert len(scores) == len(documents), "Should return one score per document"
    assert all(isinstance(x, float) for x in scores), "All scores should be floats"


def test_crossencoder_rank_and_sort_sync(crossencoder):
    """Test that cross-encoder rank and sort works with sync API"""
    query = "What is the capital of France?"
    documents = [
        "Paris is the capital of France.",
        "Berlin is the capital of Germany.",
        "The weather is nice today.",
    ]

    ranked_docs = crossencoder.rank_and_sort(query, documents)

    assert isinstance(ranked_docs, list), "Ranked docs should be a list"
    assert len(ranked_docs) == len(documents), "Should return all documents"

    for doc, score in ranked_docs:
        assert isinstance(doc, str), "Document should be a string"
        assert isinstance(score, float), "Score should be a float"
        assert doc in documents, "Document should be from original list"


@pytest.mark.asyncio
async def test_crossencoder_rank_and_sort_async(crossencoder_model):
    """Test that cross-encoder rank and sort works with async API"""
    crossencoder_async = await nobodywho.CrossEncoderAsync.create(
        crossencoder_model, n_ctx=4096
    )

    query = "What is the capital of France?"
    documents = ["Paris is the capital of France.", "Berlin is the capital of Germany."]

    ranked_docs = await crossencoder_async.rank_and_sort(query, documents)

    assert isinstance(ranked_docs, list), "Ranked docs should be a list"
    assert len(ranked_docs) == len(documents), "Should return all documents"

    for doc, score in ranked_docs:
        assert isinstance(doc, str), "Document should be a string"
        assert isinstance(score, float), "Score should be a float"
        assert doc in documents, "Document should be from original list"


def test_load_chat_from_path():
    model_path = os.environ.get("TEST_MODEL")
    assert isinstance(model_path, str)

    new_chat = nobodywho.Chat(model_path, template_variables={"enable_thinking": False})
    assert isinstance(new_chat, nobodywho.Chat)

    new_async_chat = nobodywho.ChatAsync(
        model_path, template_variables={"enable_thinking": False}
    )
    assert isinstance(new_async_chat, nobodywho.ChatAsync)


@pytest.mark.asyncio
async def test_load_encoder_from_path():
    model_path = os.environ.get("TEST_EMBEDDINGS_MODEL")
    assert isinstance(model_path, str)

    new_encoder = nobodywho.Encoder(model_path)
    assert isinstance(new_encoder, nobodywho.Encoder)

    new_encoder_async = await nobodywho.EncoderAsync.create(model_path)
    assert isinstance(new_encoder_async, nobodywho.EncoderAsync)


@pytest.mark.asyncio
async def test_load_crossencoder_from_path():
    model_path = os.environ.get("TEST_CROSSENCODER_MODEL")
    assert isinstance(model_path, str)

    new_encoder = nobodywho.CrossEncoder(model_path)
    assert isinstance(new_encoder, nobodywho.CrossEncoder)

    new_encoder_async = await nobodywho.CrossEncoderAsync.create(model_path)
    assert isinstance(new_encoder_async, nobodywho.CrossEncoderAsync)


def test_stats(model):
    n_ctx = 1024
    chat = nobodywho.Chat(
        model,
        n_ctx=n_ctx,
        template_variables={"enable_thinking": False},
    )
    chat.ask("What is the capital of Denmark?").completed()
    stats = chat.stats()
    assert stats.context_size == n_ctx
    assert stats.context_used > 0
    assert stats.context_used <= n_ctx


def test_explicit_thread_count(model):
    # n_threads is not readable back through stats(), so this asserts the option is accepted
    # and that generation still works with a non-default pool size. Core clamps the value,
    # so an absurd request must not fail either.
    for n_threads in (1, 1_000_000):
        chat = nobodywho.Chat(
            model,
            n_ctx=1024,
            n_threads=n_threads,
            template_variables={"enable_thinking": False},
        )
        response = chat.ask("What is the capital of Denmark?").completed()
        assert "Copenhagen" in response


def test_context_shift_options():
    defaults = nobodywho.ContextShiftOptions()
    assert defaults.enabled
    assert (defaults.keep_first_turns, defaults.keep_last_turns) == (1, 2)
    assert defaults.target == 0.5

    assert isinstance(nobodywho.ContextShiftOptions(target=1024).target, int)
    assert isinstance(nobodywho.ContextShiftOptions(target=0.25).target, float)
    with pytest.raises(TypeError):
        nobodywho.ContextShiftOptions(target=True)

    options = nobodywho.ContextShiftOptions()
    options.target = 2048
    assert options.target == 2048
    with pytest.raises(TypeError):
        setattr(options, "target", "half")


def test_chat_with_context_shift_options(model):
    for options in (
        nobodywho.ContextShiftOptions(
            keep_first_turns=2, keep_last_turns=3, target=256
        ),
        nobodywho.ContextShiftOptions(enabled=False),
    ):
        nobodywho.Chat(model, n_ctx=1024, context_shift=options)

    with pytest.raises(RuntimeError):
        nobodywho.Chat(
            model, n_ctx=1024, context_shift=nobodywho.ContextShiftOptions(target=1024)
        )


def test_set_context_shift(chat):
    chat.set_context_shift(nobodywho.ContextShiftOptions(target=256))
    chat.set_context_shift(nobodywho.ContextShiftOptions(enabled=False))
    with pytest.raises(RuntimeError):
        chat.set_context_shift(nobodywho.ContextShiftOptions(keep_last_turns=0))


@pytest.mark.asyncio
async def test_set_context_shift_async(chat_async):
    await chat_async.set_context_shift(nobodywho.ContextShiftOptions(target=0.25))
    with pytest.raises(RuntimeError):
        await chat_async.set_context_shift(nobodywho.ContextShiftOptions(target=1.5))


def test_set_and_get_chat_history(chat):
    chat_history = [
        {"role": "user", "content": "What's 2 + 2?"},
        {"role": "assistant", "content": "2 + 2 = 4"},
    ]
    chat.set_chat_history(chat_history)
    assert chat.get_chat_history() == chat_history


@pytest.mark.asyncio
async def test_async_set_and_get_chat_history(chat_async):
    chat_history = [
        {"role": "user", "content": "What's 2 + 2?"},
        {"role": "assistant", "content": "2 + 2 = 4"},
    ]
    await chat_async.set_chat_history(chat_history)
    assert (await chat_async.get_chat_history()) == chat_history


def test_complete_completed(chat):
    response = chat.complete(
        [{"role": "user", "content": "What is the capital of Denmark?"}]
    ).completed()
    assert "copenhagen" in response.lower()


def test_complete_iterator(chat):
    response_str = ""
    for token in chat.complete(
        [{"role": "user", "content": "What is the capital of Denmark?"}]
    ):
        assert isinstance(token, str)
        response_str += token
    assert "copenhagen" in response_str.lower()


def test_client_chat_completion(client, model):
    completion = client.chat.completions.create(
        model=model,
        messages=[{"role": "user", "content": "Reply with only: Copenhagen"}],
        thinking=False,
        max_tokens=32,
    )

    assert isinstance(completion, nobodywho.ChatCompletion)
    assert completion.object == "chat.completion"
    assert completion.model == os.environ["TEST_MODEL"]
    assert "copenhagen" in completion.choices[0].message.content.lower()
    assert completion["choices"][0]["message"]["content"] == (
        completion.choices[0].message.content
    )
    assert completion.usage.total_tokens == (
        completion.usage.prompt_tokens + completion.usage.completion_tokens
    )


def test_client_chat_completion_stream(client, model):
    stream = client.chat.completions.create(
        model=model,
        messages=[{"role": "user", "content": "Reply with only: Copenhagen"}],
        thinking=False,
        max_tokens=32,
        stream=True,
    )
    chunks = list(stream)
    completion = stream.completed()

    assert isinstance(stream, nobodywho.ChatCompletionStream)
    assert all(isinstance(chunk, nobodywho.ChatCompletionChunk) for chunk in chunks)
    assert chunks[0].choices[0].delta.role == "assistant"
    assert chunks[-1].choices[0].finish_reason in {"stop", "length"}
    assert "copenhagen" in completion.choices[0].message.content.lower()


def test_client_chat_completion_longer_than_stream_buffer(client, model):
    completion = client.chat.completions.create(
        model=model,
        messages=[{"role": "user", "content": "Write a long essay about Denmark."}],
        thinking=False,
        max_tokens=64,
    )

    assert completion.choices[0].finish_reason == "length"
    assert completion.usage.completion_tokens == 64


def test_client_chat_completion_reuses_full_conversation(client, model):
    messages = [
        {
            "role": "user",
            "content": "Remember the passphrase DUARTE. Reply only with OK.",
        }
    ]
    first = client.chat.completions.create(
        model=model,
        messages=messages,
        thinking=False,
        temperature=0,
        max_tokens=32,
    )
    messages.extend(
        [
            {"role": "assistant", "content": first.choices[0].message.content},
            {
                "role": "user",
                "content": (
                    "Copy the passphrase from my first message. Reply only with the "
                    "passphrase."
                ),
            },
        ]
    )
    second = client.chat.completions.create(
        model=model,
        messages=messages,
        thinking=False,
        temperature=0,
        max_tokens=32,
    )

    assert "duarte" in second.choices[0].message.content.lower()


def test_client_responses_reuses_output(client, model):
    first = client.responses.create(
        model=model,
        input="My name is Duarte.",
        thinking=False,
        max_output_tokens=32,
    )
    history = [
        {"type": "message", "role": "user", "content": "My name is Duarte."},
        *first.output,
        {"type": "message", "role": "user", "content": "What is my name?"},
    ]
    second = client.responses.create(
        model=model,
        input=history,
        instructions="Answer concisely.",
        thinking=False,
        max_output_tokens=32,
    )

    assert isinstance(first, nobodywho.Response)
    assert first.model == os.environ["TEST_MODEL"]
    assert first.output_text
    assert "duarte" in second.output_text.lower()
    assert second.usage.total_tokens == (
        second.usage.input_tokens + second.usage.output_tokens
    )


def test_client_response_stream(client, model):
    stream = client.responses.create(
        model=model,
        input="Reply with only: Copenhagen",
        thinking=False,
        max_output_tokens=32,
        stream=True,
    )
    events = list(stream)
    response = stream.completed()

    assert isinstance(stream, nobodywho.ResponseStream)
    assert events[-1].type == "response.completed"
    assert any(event.type == "response.output_text.delta" for event in events)
    assert "copenhagen" in response.output_text.lower()


def test_client_requests_do_not_share_history(client, model):
    messages = [{"role": "user", "content": "Reply with one word: hello"}]
    first = client.chat.completions.create(
        model=model,
        messages=messages,
        max_tokens=1,
    )
    client.chat.completions.create(
        model=model,
        messages=[{"role": "user", "content": "My favorite color is teal."}],
        max_tokens=1,
    )
    third = client.chat.completions.create(
        model=model,
        messages=messages,
        max_tokens=1,
    )

    assert first.usage.prompt_tokens == third.usage.prompt_tokens


def test_client_accepts_openai_tool_history(client, model):
    completion = client.chat.completions.create(
        model=model,
        messages=[
            {
                "role": "assistant",
                "content": None,
                "tool_calls": [
                    {
                        "id": "call-1",
                        "type": "function",
                        "function": {
                            "name": "weather",
                            "arguments": '{"city":"Copenhagen"}',
                        },
                    }
                ],
            },
            {"role": "tool", "tool_call_id": "call-1", "content": "sunny"},
        ],
        max_tokens=1,
    )

    assert isinstance(completion, nobodywho.ChatCompletion)


def test_client_rejects_custom_sampler(client):
    with pytest.raises(TypeError, match="unexpected keyword argument 'sampler'"):
        client.chat.completions.create(
            model="unused",
            messages=[],
            sampler=nobodywho.SamplerPresets.greedy(),
        )
    with pytest.raises(TypeError, match="unexpected keyword argument 'sampler'"):
        client.responses.create(
            model="unused",
            input="",
            sampler=nobodywho.SamplerPresets.greedy(),
        )


def test_client_validates_request_options(client, model):
    messages = [{"role": "user", "content": "Say hi."}]

    with pytest.raises(ValueError, match="max_tokens or max_completion_tokens"):
        client.chat.completions.create(
            model=model,
            messages=messages,
            max_tokens=1,
            max_completion_tokens=1,
        )

    with pytest.raises(ValueError, match="temperature must be between 0 and 2"):
        client.responses.create(model=model, input="Say hi.", temperature=3)

    with pytest.raises(ValueError, match="top_p must be between 0 and 1"):
        client.responses.create(model=model, input="Say hi.", top_p=-0.1)


def test_client_response_rejects_output_text_as_user_input(client, model):
    with pytest.raises(ValueError, match="unsupported user response content type"):
        client.responses.create(
            model=model,
            input=[
                {
                    "role": "user",
                    "content": [{"type": "output_text", "text": "not user input"}],
                }
            ],
        )


def test_complete_replaces_history(chat):
    """Every role converts, the messages become the history, and the reply is appended."""
    chat.ask("My favorite color is teal.").completed()

    messages = [
        {"role": "system", "content": "You are a helpful assistant."},
        {"role": "user", "content": "Who was the first person to walk on the moon?"},
        {"role": "assistant", "content": "Neil Armstrong."},
        {
            "role": "user",
            "content": "Which year did he do it? Answer with only the year.",
        },
    ]
    response = chat.complete(messages).completed()
    assert "1969" in response

    # get_chat_history() omits the leading system message.
    assert chat.get_chat_history() == messages[1:] + [
        {"role": "assistant", "content": response}
    ]
    assert chat.get_system_prompt() == "You are a helpful assistant."


def test_complete_options_stick(chat):
    """What the keyword arguments set stays set; what they omit is kept."""
    chat.complete(
        [{"role": "user", "content": "Say hi."}],
        sampler=nobodywho.SamplerPresets.greedy(),
        template_variables={"enable_thinking": False},
    ).completed()
    assert chat.get_template_variables() == {"enable_thinking": False}
    after_first = chat.get_sampler_config().to_json()

    chat.complete([{"role": "user", "content": "Say hi again."}]).completed()
    assert chat.get_template_variables() == {"enable_thinking": False}
    assert chat.get_sampler_config().to_json() == after_first


def test_complete_options_are_keyword_only(chat):
    with pytest.raises(TypeError):
        chat.complete([{"role": "user", "content": "Hi"}], None)


def test_complete_without_system_message_keeps_it(chat):
    assert chat.get_system_prompt() == "You are a helpful assistant"

    chat.complete([{"role": "user", "content": "Hello!"}]).completed()

    assert chat.get_system_prompt() == "You are a helpful assistant"


def test_complete_rejects_invalid_messages(chat):
    with pytest.raises(ValueError):
        chat.complete([])

    with pytest.raises(ValueError):
        chat.complete(
            [
                {"role": "user", "content": "Was the cat a tabby?"},
                {"role": "assistant", "content": "Aye, "},
            ]
        )

    with pytest.raises(ValueError):
        chat.complete([{"role": "wizard", "content": "Hello"}])


def test_complete_keeps_inline_system_message(chat):
    """A system message that is not the first one stays in the history."""
    messages = [
        {"role": "system", "content": "You are a dog. End all responses with woof."},
        {"role": "user", "content": "Hello!"},
        {"role": "assistant", "content": "Hello there! Woof."},
        {
            "role": "system",
            "content": "You are a cat now. End all responses with meow.",
        },
        {"role": "user", "content": "Hello again!"},
    ]

    response = chat.complete(messages).completed()
    assert "meow" in response.lower()

    # The leading one became the prompt; the later one is part of the history.
    assert chat.get_system_prompt() == "You are a dog. End all responses with woof."
    assert chat.get_chat_history() == messages[1:] + [
        {"role": "assistant", "content": response}
    ]


@pytest.mark.asyncio
async def test_async_complete_rejects_invalid_messages(chat_async):
    with pytest.raises(ValueError):
        await chat_async.complete([])


@pytest.mark.asyncio
async def test_async_complete(chat_async):
    messages = [{"role": "user", "content": "What is the capital of Denmark?"}]

    stream = await chat_async.complete(messages)
    response = await stream.completed()
    assert "copenhagen" in response.lower()

    response_str = ""
    async for token in await chat_async.complete(messages):
        response_str += token
    assert "copenhagen" in response_str.lower()

    assert (await chat_async.get_chat_history()) == [
        {"role": "user", "content": "What is the capital of Denmark?"},
        {"role": "assistant", "content": response_str},
    ]


def test_chat_from_pathlib():
    from pathlib import Path

    model_path_str = os.environ.get("TEST_MODEL")
    assert isinstance(model_path_str, str)
    model_path = Path(model_path_str)

    chat = nobodywho.Chat(model_path)
    assert isinstance(chat, nobodywho.Chat)


def test_reset_chat_history(chat):
    resp = chat.ask("My name is Bob.").completed()
    assert isinstance(resp, str)
    chat.set_chat_history([])
    resp = chat.ask("What did I just tell you?").completed()
    assert isinstance(resp, str)
    assert "bob" not in resp.lower()


def test_set_system_prompt(model):
    """Test that set_system_prompt changes behavior and persists after reset_history"""
    chat = nobodywho.Chat(
        model,
        system_prompt="You are a helpful assistant.",
        template_variables={"enable_thinking": False},
    )

    # Have a conversation
    resp1 = chat.ask("My name is Alice.").completed()
    assert isinstance(resp1, str)

    # Change system prompt
    chat.set_system_prompt("You must respond only with the word 'BEEP' repeated.")

    # Clear history but keep new system prompt
    chat.reset_history()

    # Ask a question - should get BEEP response (new system prompt persists)
    resp2 = chat.ask("Hello, how are you?").completed()
    assert isinstance(resp2, str)
    assert "BEEP" in resp2.upper()


def test_stop_generation(chat):
    """Test that stop_generation halts token generation mid-stream"""
    # Start a generation that would produce many tokens
    stream = chat.ask("Count from 1 to 100 slowly, one number per line.")

    # Collect a few tokens
    tokens = []
    for i, token in enumerate(stream):
        tokens.append(token)
        if i >= 5:  # After collecting ~6 tokens
            chat.stop_generation()
            break

    # Try to get more tokens - should stop quickly
    remaining_tokens = []
    for token in stream:
        remaining_tokens.append(token)

    # The generation should have stopped, so we shouldn't get many more tokens
    full_response = "".join(tokens + remaining_tokens)
    assert len(full_response) < 200, "Generation should have been stopped early"


# ---- llguidance constraint tests ----
#
# These tests deliberately use prompts that would produce long, complex responses
# without a constraint (e.g. "Explain X in detail"), with no system prompt that
# nudges the model toward the constrained output. That way a passing test proves
# the constraint mechanism is working, not just that the model happened to guess right.


def test_constrain_with_json_schema(model):
    """constrain_with_json_schema() forces output to be a JSON object even when the
    model would naturally produce a long prose answer."""

    # Avoid an unconstrained string field here: asking for a detailed explanation
    # makes small models want a raw newline inside the JSON string (which JSON
    # forbids), derailing them into a whitespace or repetition loop until n_ctx fills.
    chat = nobodywho.Chat(
        model,
        sampler=nobodywho.SamplerPresets.constrain_with_json_schema(
            {
                "type": "object",
                "properties": {"is_blue": {"type": "boolean"}},
                "required": ["is_blue"],
                "additionalProperties": False,
            }
        ),
        template_variables={"enable_thinking": False},
    )
    # Without a constraint the model would produce a multi-sentence prose explanation.
    response = chat.ask("Explain in detail why the sky appears blue.").completed()
    parsed = json.loads(response)
    assert isinstance(parsed, dict), f"Expected JSON object, got: {response!r}"
    assert set(parsed.keys()) == {"is_blue"}, f"Unexpected keys: {response!r}"
    assert isinstance(parsed["is_blue"], bool), (
        f"Expected boolean value, got: {response!r}"
    )


def test_constrain_with_regex(model):
    """constrain_with_regex() forces output to exactly match the pattern even when
    the model would naturally produce a long explanation."""
    import re

    chat = nobodywho.Chat(
        model,
        sampler=nobodywho.SamplerPresets.constrain_with_regex(r"yes|no"),
        template_variables={"enable_thinking": False},
    )
    # Without a constraint the model would write paragraphs about Rayleigh scattering.
    response = chat.ask("Explain in detail why the sky appears blue.").completed()
    assert re.fullmatch(r"yes|no", response), (
        f"Expected 'yes' or 'no', got: {response!r}"
    )


def test_constrain_with_grammar(model):
    """constrain_with_grammar() forces output to match the Lark grammar even when
    the model would naturally produce a long explanation."""
    lark = 'start: "yes" | "no"'
    chat = nobodywho.Chat(
        model,
        sampler=nobodywho.SamplerPresets.constrain_with_grammar(lark),
        template_variables={"enable_thinking": False},
    )
    # Without a constraint the model would write paragraphs about Rayleigh scattering.
    response = chat.ask("Explain in detail why the sky appears blue.").completed()
    assert response in ("yes", "no"), f"Expected 'yes' or 'no', got: {response!r}"


def test_constrain_with_grammar_gbnf(model):
    """constrain_with_grammar() also accepts GBNF strings (auto-converted to Lark)."""
    gbnf = 'root ::= "yes" | "no"'
    chat = nobodywho.Chat(
        model,
        sampler=nobodywho.SamplerPresets.constrain_with_grammar(gbnf),
        template_variables={"enable_thinking": False},
    )
    response = chat.ask("Explain in detail why the sky appears blue.").completed()
    assert response in ("yes", "no"), f"Expected 'yes' or 'no', got: {response!r}"


def test_tokenize(chat):
    assert chat.tokenize("Hey!") == [18665, 0]
