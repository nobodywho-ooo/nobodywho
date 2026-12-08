use std::collections::HashMap;
use std::sync::LazyLock;

use llama_cpp_2::mtmd::MtmdBitmap;
use minijinja::{Environment, Template};
use regex::Regex;
use tracing::{debug, trace, warn};

use crate::content::{ContentPart, MessageContent};
use crate::{
    chat::Message,
    errors::{RenderError, SelectTemplateError},
    tool_calling::Tool,
};

fn strftime_now(format_str: &str) -> String {
    chrono::Local::now().format(format_str).to_string()
}

pub(crate) static MINIJINJA_ENV: LazyLock<Environment> = LazyLock::new(|| {
    let mut env = Environment::new();
    env.add_function(
        "raise_exception",
        |msg: String| -> Result<(), minijinja::Error> {
            Err(minijinja::Error::new(
                minijinja::ErrorKind::InvalidOperation,
                msg,
            ))
        },
    );
    env.add_function("strftime_now", strftime_now);

    // add a bunch of python-isms, like str.split() or dict.get()
    // was introduced in #106 to fix the deepseek chat template
    env.set_unknown_method_callback(minijinja_contrib::pycompat::unknown_method_callback);
    env
});

/// Some chat templates use `{% generation %}`/`{% endgeneration %}` tags,
/// these are non-standard jinja syntax, and rely on a jinja extension used by hf transformers
/// It looks like support for extensions like this isn't coming to minijinja anytime soon:
///   https://github.com/mitsuhiko/minijinja/discussions/178
///   https://github.com/mitsuhiko/minijinja/issues/200
///   https://github.com/mitsuhiko/minijinja/issues/815
/// For now our best bet is to replace these tags with a no-op.
fn rewrite_generation_tags(template: &str) -> std::borrow::Cow<'_, str> {
    static GENERATION_TAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\{%(-?)\s*(end)?generation\s*(-?)%\}")
            .expect("generation-tag regex should compile")
    });
    GENERATION_TAG.replace_all(template, |c: &regex::Captures| {
        let keyword = if c.get(2).is_some() {
            "endif"
        } else {
            "if true"
        };
        format!("{{%{} {keyword} {}%}}", &c[1], &c[3])
    })
}

pub struct RenderedChat {
    pub text: String,
    pub bitmaps: Vec<MtmdBitmap>,
}

impl RenderedChat {
    pub fn from_text(text: String) -> Self {
        Self {
            text,
            bitmaps: vec![],
        }
    }
}

pub struct ChatTemplate {
    template: String,
    bos_token: String,
    eos_token: String,
}

impl ChatTemplate {
    pub fn new(
        original_template: &str,
        bos_token: &str,
        eos_token: &str,
    ) -> Result<Self, minijinja::Error> {
        trace!("Loading chat template: {}", original_template);

        Ok(Self {
            template: rewrite_generation_tags(original_template).into_owned(),
            bos_token: bos_token.to_string(),
            eos_token: eos_token.to_string(),
        })
    }

    fn get_template(&self) -> Result<Template<'_, '_>, minijinja::Error> {
        MINIJINJA_ENV.template_from_str(&self.template)
    }

    /// Chat templates consume `content` as a string — `message.content | trim`,
    /// `'</think>' in message.content`. Content parts must therefore reach the
    /// template flattened to text, with an mtmd marker holding each media
    /// part's position, even though they stay structured everywhere else.
    ///
    /// Raw JSON content stays structured — handing the template a real list or
    /// map is the whole point of that variant — but its `raw` envelope is
    /// stripped, since the template never reads the content back.
    fn messages_for_template(messages: &[Message]) -> Vec<serde_json::Value> {
        messages
            .iter()
            .map(|message| {
                let mut message = message.clone();
                let content = message.content_mut();
                if matches!(content, MessageContent::Parts(_)) {
                    *content = MessageContent::text(content.to_string());
                }

                let mut value =
                    serde_json::to_value(&message).expect("Message is always JSON-serializable");
                if let Some(content) = value.get_mut("content") {
                    crate::content::strip_raw_wrapper(content);
                }
                value
            })
            .collect()
    }

    /// Adds the generation prompt if `allow_generation_prompt` and the model is to answer next.
    pub fn render_jinja(
        &self,
        messages: &[Message],
        ctx: &ChatTemplateContext,
        allow_generation_prompt: bool,
    ) -> Result<String, minijinja::Error> {
        let add_generation_prompt = allow_generation_prompt
            && messages
                .last()
                .is_some_and(|msg| matches!(msg, Message::User { .. } | Message::Tool { .. }));

        let template = self.get_template()?;

        let mut context = serde_json::json!({
            "messages": Self::messages_for_template(messages),
            "add_generation_prompt": add_generation_prompt,
            "bos_token": self.bos_token,
            "eos_token": self.eos_token,
            "tools": ctx.tools,
        });
        let variables = context
            .as_object_mut()
            .expect("template context is an object");
        for (key, value) in &ctx.template_variables {
            variables.insert(key.clone(), serde_json::Value::from(*value));
        }
        // Laya needs preserve_order, but existing chat prompts use sorted object keys.
        context.sort_all_objects();
        template.render(context)
    }

    /// given a chat history where the first two messages are from system and user
    /// return a history where the first message is from user, and contains the system prompt as well.
    /// (this is what llama.cpp does for the gemma template too)
    /// `None` when it does not start that way, leaving nothing to fold.
    fn concat_system_and_first_user_messages(&self, messages: &[Message]) -> Option<Vec<Message>> {
        let [
            Message::System {
                content: system_content,
            },
            Message::User {
                content: user_content,
            },
            rest @ ..,
        ] = messages
        else {
            return None;
        };
        warn!(
            "System role not supported by this chat template. Concatenating first user message and system prompt."
        );
        // Prepend the system prompt as a text part rather than stringifying the
        // whole content, so any media in the first user message keeps its position.
        let prefix = ContentPart::text(format!("{system_content}\n\n"));
        let content = match user_content {
            MessageContent::Parts(parts) => {
                MessageContent::parts([prefix].into_iter().chain(parts.iter().cloned()))
            }
            // Raw JSON has no position to prepend into, so it flattens.
            json => MessageContent::parts([prefix, ContentPart::text(json.to_string())]),
        };
        Some(
            std::iter::once(Message::User { content })
                .chain(rest.iter().cloned())
                .collect(),
        )
    }

    /// retry a render where the system message is concatenated with the first
    /// user message. Any more system messages cannot be rendered and error.
    /// `original` is the failure that triggered the retry, returned when there is
    /// no leading system message and the template therefore failed over
    /// something else.
    fn render_without_system_role(
        &self,
        messages: &[Message],
        ctx: &ChatTemplateContext,
        allow_generation_prompt: bool,
        original: minijinja::Error,
    ) -> Result<String, RenderError> {
        if messages.iter().skip(1).any(Message::is_system) {
            return Err(RenderError::InlineSystemMessageUnsupported);
        }
        let Some(folded) = self.concat_system_and_first_user_messages(messages) else {
            // Nothing to fold, so this was not about the system role at all —
            // consecutive user messages, say. The template's own error is the
            // one worth reporting.
            return Err(original.into());
        };
        Ok(self.render_jinja(&folded, ctx, allow_generation_prompt)?)
    }

    pub fn render(
        &self,
        messages: &[Message],
        ctx: &ChatTemplateContext,
        allow_generation_prompt: bool,
    ) -> Result<String, RenderError> {
        let rendered_template = self.render_jinja(messages, ctx, allow_generation_prompt);
        let result = match rendered_template {
            Ok(rendered) => Ok(rendered),
            Err(err) => match err.kind() {
                minijinja::ErrorKind::InvalidOperation
                    if err.to_string().contains("System role not supported") =>
                {
                    debug!("Concatenating first user messages. System role not supported");
                    // this is the error message we get when rendering the gemma2 template
                    // concat the first two messages and try again
                    self.render_without_system_role(messages, ctx, allow_generation_prompt, err)
                }
                minijinja::ErrorKind::InvalidOperation
                    if err
                        .to_string()
                        .to_lowercase()
                        .contains("roles must alternate user/assistant") =>
                {
                    // this is the error we get when rendering the mistral templates,
                    // which, like gemma2, do not support the system role. Matched
                    // loosely: v0.1 raises "Conversation roles must alternate ...",
                    // v0.3 "After the optional system message, conversation roles
                    // must alternate ...".
                    debug!("Concatenating first user messages. Conversation roles must alternate");
                    self.render_without_system_role(messages, ctx, allow_generation_prompt, err)
                }
                _ => {
                    debug!(error = %err, "Template render failed with InvalidOperation:");
                    Err(err.into())
                }
            },
        }?;

        trace!(%result, "Rendered template:\n");

        Ok(result)
    }
}

pub struct ChatTemplateContext {
    /// Template variables to pass to the chat template (e.g., enable_thinking, etc.)
    pub template_variables: HashMap<String, bool>,
    pub tools: Option<Vec<Tool>>,
}

impl ChatTemplateContext {
    /// Create a new ChatTemplateContext with the given template variables and tools.
    pub fn new(template_variables: HashMap<String, bool>, tools: Option<Vec<Tool>>) -> Self {
        Self {
            template_variables,
            tools,
        }
    }
}

pub fn select_template(
    model: &llama_cpp_2::model::LlamaModel,
    with_tools: bool,
) -> Result<ChatTemplate, SelectTemplateError> {
    let default_template = model.chat_template(None)?.to_string()?;
    let tool_template = model.chat_template(Some("tool_use"));
    let vocab = model.vocab();

    let bos = vocab.bos();
    let bos = if bos.0 != -1 {
        let bos = vocab.token_to_piece(bos, true, None);
        let (bos, _) = encoding_rs::UTF_8.decode_without_bom_handling(&bos);
        bos.to_string()
    } else {
        "".to_string()
    };

    let eos = vocab.eos();
    let eos = if eos.0 != -1 {
        let eos = vocab.token_to_piece(eos, true, None);
        let (eos, _) = encoding_rs::UTF_8.decode_without_bom_handling(&eos);
        eos.to_string()
    } else {
        "".to_string()
    };

    let template = if !with_tools {
        // no tools. use default template.
        debug!("Selecting default template, no tools provided");
        default_template
    } else if let Ok(tool_template) = tool_template {
        // tools provided, and we have a tool template, use that.
        debug_assert!(tool_template.to_string()?.contains("tools"));
        debug!("Selecting tool template, tools provided");
        tool_template.to_string()?
    } else if default_template.contains("tools") {
        // tools provided, but no tool template, but the default template seems to mention tools
        debug!("Selecting default template with tool support, tools provided");
        default_template
    } else {
        // tools provided, but we have no tool-capable template
        return Err(SelectTemplateError::NoToolTemplate);
    };

    Ok(ChatTemplate::new(&template, &bos, &eos)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strftime_now() {
        // huggingface chat template docs say that `strftime_now(format_str)` should be equivalent to `datetime.now().strftime(format_str)`
        // https://huggingface.co/docs/transformers/main/chat_templating#callable-functions

        let result = strftime_now("%Y-%m-%d");
        assert!(
            result.len() == 10,
            "Expected format YYYY-MM-DD to be 10 chars"
        );

        let result = strftime_now("%H:%M:%S");
        assert!(result.len() == 8, "Expected format HH:MM:SS to be 8 chars");
    }

    #[test]
    fn test_render_string_llama3_template() {
        // Llama 3.1 template from the existing test
        let template = "{% set loop_messages = messages %}{% for message in loop_messages %}{% set content = '<|start_header_id|>' + message['role'] + '<|end_header_id|>\n\n'+ message['content'] | trim + '<|eot_id|>' %}{% if loop.index0 == 0 %}{% set content = bos_token + content %}{% endif %}{{ content }}{% endfor %}{{ '<|start_header_id|>assistant<|end_header_id|>\n\n' }}";

        let bos = "<|begin_of_text|>";
        let eos = "<|end_of_text|>";
        let mut template_vars = HashMap::default();
        template_vars.insert("enable_thinking".to_string(), true);
        let ctx = ChatTemplateContext {
            template_variables: template_vars,
            tools: None,
        };

        let chat_template = ChatTemplate::new(template, bos, eos).unwrap();

        // Test 1: Single user message
        let mut messages = vec![Message::new_user("Hello, world!")];
        let rendered = chat_template.render(&messages, &ctx, true).unwrap();

        let expected = "<|begin_of_text|><|start_header_id|>user<|end_header_id|>\n\nHello, world!<|eot_id|><|start_header_id|>assistant<|end_header_id|>\n\n";
        assert_eq!(rendered, expected);

        // Test 2: Add assistant response
        messages.push(Message::new_assistant("Hi there! How can I help?"));
        let rendered2 = chat_template.render(&messages, &ctx, true).unwrap();

        let expected2 = "<|begin_of_text|><|start_header_id|>user<|end_header_id|>\n\nHello, world!<|eot_id|><|start_header_id|>assistant<|end_header_id|>\n\nHi there! How can I help?<|eot_id|><|start_header_id|>assistant<|end_header_id|>\n\n";
        assert_eq!(rendered2, expected2);

        // Test 3: Multi-turn conversation
        messages.push(Message::new_user("What's the weather like?"));
        messages.push(Message::new_assistant(
            "I don't have access to weather data.",
        ));
        let rendered3 = chat_template.render(&messages, &ctx, true).unwrap();

        assert!(rendered3.starts_with(
            "<|begin_of_text|><|start_header_id|>user<|end_header_id|>\n\nHello, world!<|eot_id|>"
        ));
        assert!(rendered3.contains(
            "<|start_header_id|>user<|end_header_id|>\n\nWhat's the weather like?<|eot_id|>"
        ));
        assert!(rendered3.contains("<|start_header_id|>assistant<|end_header_id|>\n\nI don't have access to weather data.<|eot_id|>"));
        assert!(rendered3.ends_with("<|start_header_id|>assistant<|end_header_id|>\n\n"));

        // Test 4: System message (if added first)
        let messages = vec![
            Message::new_system("You are a helpful assistant."),
            Message::new_user("Hi"),
        ];
        let rendered4 = chat_template.render(&messages, &ctx, true).unwrap();

        println!("{:?}", rendered4);

        assert!(rendered4.starts_with("<|begin_of_text|><|start_header_id|>system<|end_header_id|>\n\nYou are a helpful assistant.<|eot_id|>"));
        assert!(rendered4.contains("<|start_header_id|>user<|end_header_id|>\n\nHi<|eot_id|>"));
        assert!(rendered4.ends_with("<|start_header_id|>assistant<|end_header_id|>\n\n"));
    }

    #[test]
    fn test_render_string_deepseek_template() {
        // DeepSeek template from the existing test
        let template = "{% if not add_generation_prompt is defined %}{% set add_generation_prompt = false %}{% endif %}{% set ns = namespace(is_first=false, is_tool=false, is_output_first=true, system_prompt='') %}{%- for message in messages %}{%- if message['role'] == 'system' %}{% set ns.system_prompt = message['content'] %}{%- endif %}{%- endfor %}{{bos_token}}{{ns.system_prompt}}{%- for message in messages %}{%- if message['role'] == 'user' %}{%- set ns.is_tool = false -%}{{'<｜User｜>' + message['content']}}{%- endif %}{%- if message['role'] == 'assistant' and message['content'] is none %}{%- set ns.is_tool = false -%}{%- for tool in message['tool_calls']%}{%- if not ns.is_first %}{{'<｜Assistant｜><｜tool▁calls▁begin｜><｜tool▁call▁begin｜>' + tool['type'] + '<｜tool▁sep｜>' + tool['function']['name'] + '\\n' + '```json' + '\\n' + tool['function']['arguments'] + '\\n' + '```' + '<｜tool▁call▁end｜>'}}{%- set ns.is_first = true -%}{%- else %}{{'\\n' + '<｜tool▁call▁begin｜>' + tool['type'] + '<｜tool▁sep｜>' + tool['function']['name'] + '\\n' + '```json' + '\\n' + tool['function']['arguments'] + '\\n' + '```' + '<｜tool▁call▁end｜>'}}{{'<｜tool▁calls▁end｜><｜end▁of▁sentence｜>'}}{%- endif %}{%- endfor %}{%- endif %}{%- if message['role'] == 'assistant' and message['content'] is not none %}{%- if ns.is_tool %}{{'<｜tool▁outputs▁end｜>' + message['content'] + '<｜end▁of▁sentence｜>'}}{%- set ns.is_tool = false -%}{%- else %}{% set content = message['content'] %}{% if '</think>' in content %}{% set content = content.split('</think>')[-1] %}{% endif %}{{'<｜Assistant｜>' + content + '<｜end▁of▁sentence｜>'}}{%- endif %}{%- endif %}{%- if message['role'] == 'tool' %}{%- set ns.is_tool = true -%}{%- if ns.is_output_first %}{{'<｜tool▁outputs▁begin｜><｜tool▁output▁begin｜>' + message['content'] + '<｜tool▁output▁end｜>'}}{%- set ns.is_output_first = false %}{%- else %}{{'\\n<｜tool▁output▁begin｜>' + message['content'] + '<｜tool▁output▁end｜>'}}{%- endif %}{%- endif %}{%- endfor -%}{% if ns.is_tool %}{{'<｜tool▁outputs▁end｜>'}}{% endif %}{% if add_generation_prompt and not ns.is_tool %}{{'<｜Assistant｜>'}}{% endif %}";

        let bos = "<|bos|>";
        let eos = "<|eos|>";

        let mut template_vars = HashMap::default();
        template_vars.insert("enable_thinking".to_string(), true);
        let ctx = ChatTemplateContext {
            template_variables: template_vars,
            tools: None,
        };

        let chat_template = ChatTemplate::new(template, bos, eos).unwrap();

        // Test 1: Single user message
        let mut messages = vec![Message::new_user("Hello, world!")];
        let rendered = chat_template.render(&messages, &ctx, true).unwrap();

        // render_string sets add_generation_prompt to true for user messages, so <｜Assistant｜> is added
        let expected = "<|bos|><｜User｜>Hello, world!<｜Assistant｜>";
        assert_eq!(rendered, expected);

        // Test 2: Add assistant response
        messages.push(Message::new_assistant("Hi there! How can I help?"));
        let rendered2 = chat_template.render(&messages, &ctx, true).unwrap();

        let expected2 = "<|bos|><｜User｜>Hello, world!<｜Assistant｜>Hi there! How can I help?<｜end▁of▁sentence｜>";
        assert_eq!(rendered2, expected2);

        // Test 3: Assistant message with thinking block
        messages.push(Message::new_user("Can you help me?"));
        messages.push(Message::new_assistant(
            "<think>The user is asking for help</think>I'd be happy to assist you!",
        ));
        let rendered3 = chat_template.render(&messages, &ctx, true).unwrap();

        // The thinking block should be stripped out, only the content after </think> should remain
        assert!(
            rendered3.contains("<｜Assistant｜>I'd be happy to assist you!<｜end▁of▁sentence｜>")
        );
        assert!(!rendered3.contains("<think>"));
        assert!(!rendered3.contains("</think>"));

        // Test 4: System message
        let messages = vec![
            Message::new_system("You are a helpful assistant."),
            Message::new_user("Hi"),
        ];
        let rendered4 = chat_template.render(&messages, &ctx, true).unwrap();

        let expected4 =
            "<|bos|>You are a helpful assistant.<｜User｜>Hi<｜Assistant｜>".to_string();
        assert_eq!(rendered4, expected4);

        // Test 5: Multi-turn conversation
        let messages = vec![
            Message::new_user("What's 2+2?"),
            Message::new_assistant("4"),
            Message::new_user("Thanks!"),
        ];
        let rendered5 = chat_template.render(&messages, &ctx, true).unwrap();

        let expected5 = "<|bos|><｜User｜>What's 2+2?<｜Assistant｜>4<｜end▁of▁sentence｜><｜User｜>Thanks!<｜Assistant｜>";
        assert_eq!(rendered5, expected5);

        // Test 6: Empty messages (no generation prompt by default)
        let messages: Vec<Message> = vec![];
        let rendered6 = chat_template.render(&messages, &ctx, true).unwrap();

        let expected6 = "<|bos|>";
        assert_eq!(rendered6, expected6);
    }

    #[test]
    fn test_render_string_qwen3_template() {
        // Qwen3 template from the existing test
        let template = "{%- if tools %}\n    {{- '<|im_start|>system\\n' }}\n    {%- if messages[0].role == 'system' %}\n        {{- messages[0].content + '\\n\\n' }}\n    {%- endif %}\n    {{- \"# Tools\\n\\nYou may call one or more functions to assist with the user query.\\n\\nYou are provided with function signatures within <tools></tools> XML tags:\\n<tools>\" }}\n    {%- for tool in tools %}\n        {{- \"\\n\" }}\n        {{- tool | tojson }}\n    {%- endfor %}\n    {{- \"\\n</tools>\\n\\nFor each function call, return a json object with function name and arguments within <tool_call></tool_call> XML tags:\\n<tool_call>\\n{\\\"name\\\": <function-name>, \\\"arguments\\\": <args-json-object>}\\n</tool_call><|im_end|>\\n\" }}\n{%- else %}\n    {%- if messages[0].role == 'system' %}\n        {{- '<|im_start|>system\\n' + messages[0].content + '<|im_end|>\\n' }}\n    {%- endif %}\n{%- endif %}\n{%- set ns = namespace(multi_step_tool=true, last_query_index=messages|length - 1) %}\n{%- for message in messages[::-1] %}\n    {%- set index = (messages|length - 1) - loop.index0 %}\n    {%- if ns.multi_step_tool and message.role == \"user\" and not(message.content.startswith('<tool_response>') and message.content.endswith('</tool_response>')) %}\n        {%- set ns.multi_step_tool = false %}\n        {%- set ns.last_query_index = index %}\n    {%- endif %}\n{%- endfor %}\n{%- for message in messages %}\n    {%- if (message.role == \"user\") or (message.role == \"system\" and not loop.first) %}\n        {{- '<|im_start|>' + message.role + '\\n' + message.content + '<|im_end|>' + '\\n' }}\n    {%- elif message.role == \"assistant\" %}\n        {%- set content = message.content %}\n        {%- set reasoning_content = '' %}\n        {%- if message.reasoning_content is defined and message.reasoning_content is not none %}\n            {%- set reasoning_content = message.reasoning_content %}\n        {%- else %}\n            {%- if '</think>' in message.content %}\n                {%- set content = message.content.split('</think>')[-1].lstrip('\\n') %}\n                {%- set reasoning_content = message.content.split('</think>')[0].rstrip('\\n').split('<think>')[-1].lstrip('\\n') %}\n            {%- endif %}\n        {%- endif %}\n        {%- if loop.index0 > ns.last_query_index %}\n            {%- if loop.last or (not loop.last and reasoning_content) %}\n                {{- '<|im_start|>' + message.role + '\\n<think>\\n' + reasoning_content.strip('\\n') + '\\n</think>\\n\\n' + content.lstrip('\\n') }}\n            {%- else %}\n                {{- '<|im_start|>' + message.role + '\\n' + content }}\n            {%- endif %}\n        {%- else %}\n            {{- '<|im_start|>' + message.role + '\\n' + content }}\n        {%- endif %}\n        {%- if message.tool_calls %}\n            {%- for tool_call in message.tool_calls %}\n                {%- if (loop.first and content) or (not loop.first) %}\n                    {{- '\\n' }}\n                {%- endif %}\n                {%- if tool_call.function %}\n                    {%- set tool_call = tool_call.function %}\n                {%- endif %}\n                {{- '<tool_call>\\n{\"name\": \"' }}\n                {{- tool_call.name }}\n                {{- '\", \"arguments\": ' }}\n                {%- if tool_call.arguments is string %}\n                    {{- tool_call.arguments }}\n                {%- else %}\n                    {{- tool_call.arguments | tojson }}\n                {%- endif %}\n                {{- '}\\n</tool_call>' }}\n            {%- endfor %}\n        {%- endif %}\n        {{- '<|im_end|>\\n' }}\n    {%- elif message.role == \"tool\" %}\n        {%- if loop.first or (messages[loop.index0 - 1].role != \"tool\") %}\n            {{- '<|im_start|>user' }}\n        {%- endif %}\n        {{- '\\n<tool_response>\\n' }}\n        {{- message.content }}\n        {{- '\\n</tool_response>' }}\n        {%- if loop.last or (messages[loop.index0 + 1].role != \"tool\") %}\n            {{- '<|im_end|>\\n' }}\n        {%- endif %}\n    {%- endif %}\n{%- endfor %}\n{%- if add_generation_prompt %}\n    {{- '<|im_start|>assistant\\n' }}\n    {%- if enable_thinking is defined and enable_thinking is false %}\n        {{- '<think>\\n\\n</think>\\n\\n' }}\n    {%- endif %}\n{%- endif %}";

        let bos = "";
        let eos = "";

        let mut template_vars = HashMap::default();
        template_vars.insert("enable_thinking".to_string(), true);
        let ctx = ChatTemplateContext {
            template_variables: template_vars,
            tools: None,
        };
        let chat_template = ChatTemplate::new(template, bos, eos).unwrap();

        // Test 1: Single user message
        let mut messages = vec![Message::new_user("Hi, robot!")];
        let rendered = chat_template.render(&messages, &ctx, true).unwrap();

        let expected = "<|im_start|>user\nHi, robot!<|im_end|>\n<|im_start|>assistant\n";
        assert_eq!(rendered, expected);
        assert_eq!(
            chat_template.render(&messages, &ctx, false).unwrap(),
            "<|im_start|>user\nHi, robot!<|im_end|>\n"
        );

        // Test 2: Add assistant response with thinking
        messages.push(Message::new_assistant("<think>\nHm... That's a tough cookie. I think the answer is probably 42.\nCould it be something else?\nNah... It's 42!\n</think>\nThe answer is 42!"));
        let rendered2 = chat_template.render(&messages, &ctx, true).unwrap();

        // The thinking block should be included in the output for Qwen3
        let expected2 = "<|im_start|>user\nHi, robot!<|im_end|>\n<|im_start|>assistant\n<think>\nHm... That's a tough cookie. I think the answer is probably 42.\nCould it be something else?\nNah... It's 42!\n</think>\n\nThe answer is 42!<|im_end|>\n";
        assert_eq!(rendered2, expected2);

        // Test 3: System message
        let messages = vec![
            Message::new_system("You are a helpful assistant."),
            Message::new_user("Hello"),
        ];
        let rendered3 = chat_template.render(&messages, &ctx, true).unwrap();

        let expected3 = "<|im_start|>system\nYou are a helpful assistant.<|im_end|>\n<|im_start|>user\nHello<|im_end|>\n<|im_start|>assistant\n";
        assert_eq!(rendered3, expected3);

        // Test 4: Multi-turn conversation
        let messages = vec![
            Message::new_user("What's 2+2?"),
            Message::new_assistant("4"),
            Message::new_user("Thanks!"),
        ];
        let rendered4 = chat_template.render(&messages, &ctx, true).unwrap();

        let expected4 = "<|im_start|>user\nWhat's 2+2?<|im_end|>\n<|im_start|>assistant\n4<|im_end|>\n<|im_start|>user\nThanks!<|im_end|>\n<|im_start|>assistant\n";
        assert_eq!(rendered4, expected4);

        // Test 5: Assistant message without thinking
        let messages = vec![
            Message::new_user("Hello"),
            Message::new_assistant("Hi there!"),
        ];
        let rendered5 = chat_template.render(&messages, &ctx, true).unwrap();

        // The template now includes empty thinking blocks for assistant messages
        let expected5 = "<|im_start|>user\nHello<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\nHi there!<|im_end|>\n";
        assert_eq!(rendered5, expected5);
    }

    /// A system message that is not the first one renders where it sits, for the
    /// templates that emit the system role anywhere in the conversation.
    #[test]
    fn test_render_inline_system_message() {
        // Llama 3.1, which renders every message with its own role header.
        let template = "{% set loop_messages = messages %}{% for message in loop_messages %}{% set content = '<|start_header_id|>' + message['role'] + '<|end_header_id|>\n\n'+ message['content'] | trim + '<|eot_id|>' %}{% if loop.index0 == 0 %}{% set content = bos_token + content %}{% endif %}{{ content }}{% endfor %}{{ '<|start_header_id|>assistant<|end_header_id|>\n\n' }}";
        let chat_template = ChatTemplate::new(template, "<|begin_of_text|>", "<|end_of_text|>")
            .expect("template should compile");
        let ctx = ChatTemplateContext {
            template_variables: HashMap::default(),
            tools: None,
        };

        let rendered = chat_template
            .render(
                &[
                    Message::new_system("You are terse."),
                    Message::new_user("Hi"),
                    Message::new_assistant("Hey."),
                    Message::new_system("Now answer in French."),
                    Message::new_user("How are you?"),
                ],
                &ctx,
                true,
            )
            .unwrap();

        assert!(rendered.starts_with("<|begin_of_text|><|start_header_id|>system<|end_header_id|>\n\nYou are terse.<|eot_id|>"));
        assert!(rendered.contains(
            "<|start_header_id|>system<|end_header_id|>\n\nNow answer in French.<|eot_id|>\
             <|start_header_id|>user<|end_header_id|>\n\nHow are you?<|eot_id|>"
        ));
        assert!(rendered.ends_with("<|start_header_id|>assistant<|end_header_id|>\n\n"));
    }

    /// Templates without a system role get the system prompt folded into the
    /// first user message. A system message further in has nowhere to go, so it
    /// is an error rather than a silently misplaced instruction.
    #[test]
    fn test_render_inline_system_message_without_system_role() {
        // Gemma 2 style: the template raises as soon as it sees the system role.
        let template = "{% for message in messages %}{% if message['role'] == 'system' %}{{ raise_exception('System role not supported') }}{% endif %}{{ message['role'] }}: {{ message['content'] }}\n{% endfor %}";
        let chat_template = ChatTemplate::new(template, "", "").expect("template should compile");
        let ctx = ChatTemplateContext {
            template_variables: HashMap::default(),
            tools: None,
        };

        // A leading system message is still folded into the first user message.
        let rendered = chat_template
            .render(
                &[
                    Message::new_system("You are terse."),
                    Message::new_user("Hi"),
                ],
                &ctx,
                true,
            )
            .unwrap();
        assert_eq!(rendered, "user: You are terse.\n\nHi\n");

        // A later one is not. Both fallback arms share this check, so the
        // alternating-roles arm (mistral v0.3) behaves the same way.
        let err = chat_template
            .render(
                &[
                    Message::new_system("You are terse."),
                    Message::new_user("Hi"),
                    Message::new_assistant("Hey."),
                    Message::new_system("Now answer in French."),
                    Message::new_user("How are you?"),
                ],
                &ctx,
                true,
            )
            .unwrap_err();
        assert!(
            matches!(err, RenderError::InlineSystemMessageUnsupported),
            "{err:?}"
        );
    }

    /// The alternation fallback fires on the error text alone, but a template
    /// raises that for any non-alternating history — two user messages in a row,
    /// which a chat history may legally hold. There is no system message to fold
    /// there, so the template's own error is what comes back.
    #[test]
    fn test_alternation_error_without_system_message_is_not_rewritten() {
        // Mistral v0.3 style: raises unless the roles strictly alternate.
        let template = "{% for message in messages %}\
             {% if (message['role'] == 'user') != (loop.index0 % 2 == 0) %}\
             {{ raise_exception('After the optional system message, conversation roles must alternate user/assistant/user/assistant/...') }}\
             {% endif %}{{ message['role'] }}: {{ message['content'] }}\n{% endfor %}";
        let chat_template = ChatTemplate::new(template, "", "").expect("template should compile");
        let ctx = ChatTemplateContext {
            template_variables: HashMap::default(),
            tools: None,
        };

        let err = chat_template
            .render(
                &[Message::new_user("Hi"), Message::new_user("Still there?")],
                &ctx,
                true,
            )
            .unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("roles must alternate"),
            "the template's own error should survive: {message}"
        );
        assert!(
            !message.contains("Cannot replace system prompt"),
            "the fallback should not have been attempted: {message}"
        );
    }

    #[test]
    fn test_rewrite_generation_tags() {
        // Tags become no-op if/endif; whitespace-control markers preserved.
        assert_eq!(
            rewrite_generation_tags("a{%- generation -%}b{%- endgeneration -%}c"),
            "a{%- if true -%}b{%- endif -%}c"
        );
        assert_eq!(
            rewrite_generation_tags("a{% generation %}b{% endgeneration %}c"),
            "a{% if true %}b{% endif %}c"
        );
        assert_eq!(
            rewrite_generation_tags("a{%-generation-%}b{%-endgeneration-%}c"),
            "a{%- if true -%}b{%- endif -%}c"
        );
        // `add_generation_prompt` must NOT be touched.
        let untouched = "{%- if add_generation_prompt -%}x{%- endif -%}";
        assert_eq!(rewrite_generation_tags(untouched), untouched);
    }

    #[test]
    fn test_render_lfm2_5_generation_block_template() {
        // Mirrors the LFM2.5-VL template structure that crashed in issue #558:
        // the assistant turn is wrapped in a `{%- generation -%}` block, which
        // minijinja cannot parse until we strip the delimiters.
        let template = "{{- bos_token -}}\n\
            {%- for message in messages -%}\n\
                {{- \"<|im_start|>\" + message.role + \"\\n\" -}}\n\
                {%- if message.role == \"assistant\" -%}\n\
                    {%- generation -%}\n\
                    {{- message.content + \"<|im_end|>\\n\" -}}\n\
                    {%- endgeneration -%}\n\
                {%- else -%}\n\
                    {{- message.content + \"<|im_end|>\\n\" -}}\n\
                {%- endif -%}\n\
            {%- endfor -%}\n\
            {%- if add_generation_prompt -%}\n\
                {{- \"<|im_start|>assistant\\n\" -}}\n\
            {%- endif -%}";

        let ctx = ChatTemplateContext {
            template_variables: HashMap::default(),
            tools: None,
        };
        // `ChatTemplate::new` must not error (previously: "unknown statement generation").
        let chat_template = ChatTemplate::new(template, "<bos>", "<eos>").unwrap();

        // Pending user turn -> generation prompt appended.
        let rendered = chat_template
            .render(&[Message::new_user("Hi")], &ctx, true)
            .unwrap();
        assert_eq!(
            rendered,
            "<bos><|im_start|>user\nHi<|im_end|>\n<|im_start|>assistant\n"
        );

        // Assistant content inside the (now-stripped) generation block is preserved.
        let rendered2 = chat_template
            .render(
                &[Message::new_user("Hi"), Message::new_assistant("Hello")],
                &ctx,
                true,
            )
            .unwrap();
        assert_eq!(
            rendered2,
            "<bos><|im_start|>user\nHi<|im_end|>\n<|im_start|>assistant\nHello<|im_end|>\n"
        );
    }

    /// A template written for structured turns iterates `content` itself, so raw
    /// JSON has to arrive as a real list — never inside its `raw` envelope.
    #[test]
    fn test_render_json_content_reaches_template_unwrapped() {
        let template = "{% for message in messages %}\
             {% for part in message['content'] %}[{{ part['type'] }}:{{ part['text'] }}]\
             {% endfor %}{% endfor %}";
        let ctx = ChatTemplateContext {
            template_variables: HashMap::default(),
            tools: None,
        };
        let chat_template = ChatTemplate::new(template, "<bos>", "<eos>").unwrap();

        // Part-shaped, so serializing it for the history needs the `raw` wrapper.
        let content = MessageContent::from_json(serde_json::json!([
            {"type": "text", "text": "one"},
            {"type": "text", "text": "two"},
        ]));

        let rendered = chat_template
            .render_jinja(&[Message::User { content }], &ctx, true)
            .unwrap();
        assert_eq!(rendered, "[text:one][text:two]");
    }

    /// A translation turn whose parts carry custom fields. It is `type`-tagged,
    /// so it needs the `raw` wrapper on the way out, and must still reach the
    /// template as a list.
    #[test]
    fn test_render_json_content_with_custom_part_fields() {
        let template = "{% for message in messages %}\
             {% for part in message['content'] %}{{ part['source_lang'] }}->{{ part['target_lang'] }}\
             {% endfor %}{% endfor %}";
        let ctx = ChatTemplateContext {
            template_variables: HashMap::default(),
            tools: None,
        };
        let chat_template = ChatTemplate::new(template, "<bos>", "<eos>").unwrap();

        let content = MessageContent::from_json(serde_json::json!([
            {"type": "text", "source_lang": "en", "target_lang": "fr"},
        ]));

        let rendered = chat_template
            .render_jinja(&[Message::User { content }], &ctx, true)
            .unwrap();
        assert_eq!(rendered, "en->fr");
    }

    #[test]
    fn test_chat_json_order_stays_sorted() {
        let content = serde_json::json!({"z": {"z": 1, "a": 2}, "a": 3});
        let ctx =
            ChatTemplateContext::new(HashMap::new(), Some(vec![Tool::python(None, None, None)]));
        let template = ChatTemplate::new(
            "{{ messages[0].content | tojson }}|{{ tools | tojson }}",
            "",
            "",
        )
        .unwrap();
        let rendered = template
            .render_jinja(
                &[Message::User {
                    content: MessageContent::from_json(content.clone()),
                }],
                &ctx,
                false,
            )
            .unwrap();
        let mut expected_content = content;
        expected_content.sort_all_objects();
        let mut expected_tools = serde_json::to_value(&ctx.tools).unwrap();
        expected_tools.sort_all_objects();
        assert_eq!(rendered, format!("{}|{}", expected_content, expected_tools),);
    }

    /// An empty JSON array is part-shaped too, so it also gets wrapped on the
    /// way out — and must still render as an empty list.
    #[test]
    fn test_render_empty_json_content_reaches_template_unwrapped() {
        let template = "{% for message in messages %}{{ message['content'] | length }}{% endfor %}";
        let ctx = ChatTemplateContext {
            template_variables: HashMap::default(),
            tools: None,
        };
        let chat_template = ChatTemplate::new(template, "<bos>", "<eos>").unwrap();

        let content = MessageContent::from_json(serde_json::json!([]));
        let rendered = chat_template
            .render_jinja(&[Message::User { content }], &ctx, true)
            .unwrap();
        assert_eq!(rendered, "0");
    }
}
