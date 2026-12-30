//! Tools a model can call, and the calls it makes. How a model writes calls
//! is up to its [`crate::output_format::OutputFormat`].

use bashkit::{ExecutionLimits, InMemoryFs};
use monty::MontyRun;
use monty_types::{
    CompileOptions, DEFAULT_MAX_SUSPENSIONS, PrintWriter, ResourceLimits, ResourceTracker,
};
use rand::distr::{Alphanumeric, SampleString};
use serde::{Deserialize, Serialize, ser::Serializer};
use std::{sync::Arc, time::Duration};

/// A tool that can be called by the LLM.
#[derive(Clone)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub json_schema: serde_json::Value,
    pub function: Arc<dyn Fn(serde_json::Value) -> String + Send + Sync>,
}

impl std::fmt::Debug for Tool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tool")
            .field("name", &self.name)
            .field("description", &self.description)
            .field("json_schema", &self.json_schema)
            .field("function", &"<function>")
            .finish()
    }
}

impl Tool {
    pub fn new<S: Into<String>>(
        name: S,
        description: S,
        json_schema: serde_json::Value,
        function: Arc<dyn Fn(serde_json::Value) -> String + Send + Sync>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            json_schema,
            function,
        }
    }

    pub fn python(
        max_duration: Option<Duration>,
        max_memory: Option<usize>,
        max_recursion_depth: Option<usize>,
    ) -> Self {
        Tool::new(
            "run_python",
            "Run a Python snippet and return its printed output. All values must be hardcoded in the code.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "code": {
                        "type": "string",
                        "description": "
                        Self-contained Python code with all values hardcoded. Use print() to produce output.
                        Limitations of the Python interpreter:
                        - No class definitions (use dicts or plain variables instead)
                        - No match statements (use if/elif chains instead)
                        - No third-party libraries (no numpy, requests, etc.)
                        - Standard library is limited to: sys, os, typing, asyncio, re
                        - No direct filesystem, network, or environment variable access
                        "
                    }
                },
                "required": ["code"]
            }),
            Arc::new({
                move |args: serde_json::Value| -> String {
                    let Some(code) = args.get("code").and_then(|c| c.as_str()) else {
                        return "ERROR: Code parameter could not be extracted".to_string();
                    };

                    let runner = match MontyRun::new(
                        code.to_string(),
                        "script.py",
                        vec![],
                        CompileOptions::default(),
                    ) {
                        Ok(runner) => runner,
                        Err(e) => return format!("ERROR: Failed to create Python runner: {e}"),
                    };

                    let mut output = String::new();
                    let limits = ResourceLimits {
                        max_duration,
                        max_memory,
                        gc_interval: None, // we dont let the user configure this
                        max_recursion_depth: max_recursion_depth.unwrap_or(usize::MAX),
                        max_suspensions: DEFAULT_MAX_SUSPENSIONS, // we dont let the user configure this
                    };

                    match runner.run(
                        vec![],
                        ResourceTracker::new(limits),
                        PrintWriter::collect_string(&mut output),
                    ) {
                        Ok(_) => output,
                        Err(e) => format!("ERROR: Failed to run Python code: {e}"),
                    }
                }
            }),
        )
    }

    pub fn bash(max_commands: Option<usize>) -> Self {
        Tool::new(
            "run_bash",
            "Run a bash snippet and return its stdout (and stderr if non-empty). All values must be hardcoded in the commands.",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "commands": {
                        "type": "string",
                        "description": "
                        Self-contained bash commands with all values hardcoded.
                        Limitations of the bash interpreter:
                        - In-memory filesystem only (no persistent state between calls)
                        - No network access
                        - No access to host environment variables or host filesystem
                        "
                    }
                },
                "required": ["commands"]
            }),
            Arc::new({
                move |args: serde_json::Value| -> String {
                    let Some(commands) = args.get("commands").and_then(|c| c.as_str()) else {
                        return "ERROR: commands parameter could not be extracted".to_string();
                    };

                    // bashkit requires a Tokio reactor (for timers, I/O, etc.),
                    // so we need a Tokio runtime here rather than futures::executor.
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("failed to create tokio runtime for bash tool");
                    rt.block_on(async {
                        let fs = std::sync::Arc::new(InMemoryFs::new());
                        let limits = if let Some(max_cmds) = max_commands {
                            ExecutionLimits::new().max_commands(max_cmds)
                        } else {
                            ExecutionLimits::new()
                        };
                        let mut bash = bashkit::Bash::builder().fs(fs).limits(limits).build();

                        match bash.exec(commands).await {
                            Ok(result) => {
                                let mut output = result.stdout.text_lossy().to_string();
                                if !result.stderr.is_empty() {
                                    if !output.is_empty() {
                                        output.push('\n');
                                    }
                                    output.push_str("STDERR: ");
                                    output.push_str(&result.stderr.text_lossy());
                                }
                                output
                            }
                            Err(e) => format!("ERROR: {e}"),
                        }
                    })
                }
            }),
        )
    }
}

// Serialize tools according to https://huggingface.co/blog/unified-tool-use
impl Serialize for Tool {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serde_json::json!({
            "type": "function",
            "function": {
                "name": &self.name,
                "description": &self.description,
                "parameters": &self.json_schema,
            }
        })
        .serialize(serializer)
    }
}

/// A tool call extracted from LLM output.
#[derive(Debug, Deserialize, Clone, PartialEq)]
#[serde(from = "ToolCallShape")]
pub struct ToolCall {
    /// Ties the call to its result. Always set on the calls a model makes here;
    /// a call from elsewhere keeps the id it came with, if any.
    pub id: Option<String>,
    pub name: String,
    pub arguments: serde_json::Value,
}

impl ToolCall {
    /// Nine alphanumeric characters, the only ids some Mistral templates accept.
    pub(crate) fn with_new_id(mut self) -> Self {
        self.id = Some(Alphanumeric.sample_string(&mut rand::rng(), 9));
        self
    }
}

/// The shapes a call can be read from: the one it serializes to, or flat.
#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = r#"invalid tool call: expected {"function": {"name": "...", "arguments": {...}}} or {"name": "...", "arguments": {...}}, with an optional string "id""#
)]
enum ToolCallShape {
    Nested {
        id: Option<String>,
        function: FunctionCall,
    },
    Flat {
        id: Option<String>,
        #[serde(flatten)]
        function: FunctionCall,
    },
}

#[derive(Deserialize)]
struct FunctionCall {
    name: String,
    arguments: serde_json::Value,
}

impl From<ToolCallShape> for ToolCall {
    fn from(shape: ToolCallShape) -> Self {
        let (ToolCallShape::Nested { id, function } | ToolCallShape::Flat { id, function }) = shape;
        Self {
            id,
            name: function.name,
            arguments: function.arguments,
        }
    }
}

// Serialize tools according to https://huggingface.co/blog/unified-tool-use
impl Serialize for ToolCall {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut call = serde_json::json!({
            "type" : "function",
            "function": {
                "name": &self.name,
                "arguments": &self.arguments,
            }
        });
        if let Some(id) = &self.id {
            call["id"] = id.as_str().into();
        }
        call.serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_tool_serialization() {
        let tool = Tool {
            name: "test_tool".to_string(),
            description: "A test tool".to_string(),
            json_schema: json!({"type": "object"}),
            function: Arc::new(|_| "result".to_string()),
        };

        let serialized = match serde_json::to_value(&tool) {
            Ok(s) => s,
            Err(e) => panic!("Serialization of tool failed: {}", e),
        };
        assert_eq!(
            serialized,
            json!({
                "type": "function",
                "function": {
                    "name": "test_tool",
                    "description": "A test tool",
                    "parameters": {"type": "object"}
                }
            })
        );
    }

    #[test]
    fn test_tool_call_serialization() {
        let mut tool_call = ToolCall {
            id: None,
            name: "test_tool".to_string(),
            arguments: json!({"arg": "value"}),
        };
        let mut expected = json!({
            "type" : "function",
            "function": {
                "name": "test_tool",
                "arguments": {"arg": "value"}
            }
        });
        assert_eq!(serde_json::to_value(&tool_call).unwrap(), expected);

        tool_call.id = Some("call_1".to_string());
        expected["id"] = "call_1".into();
        assert_eq!(serde_json::to_value(&tool_call).unwrap(), expected);
    }

    #[test]
    fn tool_calls_read_back_from_either_shape() {
        for id in [None, Some("call_1".to_string())] {
            let call = ToolCall {
                id: id.clone(),
                name: "test_tool".to_string(),
                arguments: json!({"arg": "value"}),
            };
            let nested = serde_json::to_value(&call).unwrap();
            let flat = json!({"id": id, "name": "test_tool", "arguments": {"arg": "value"}});
            for shape in [nested, flat] {
                assert_eq!(serde_json::from_value::<ToolCall>(shape).unwrap(), call);
            }
        }
    }

    #[test]
    fn an_unreadable_tool_call_says_what_was_expected() {
        for shape in [
            json!({"function": {"arguments": {}}}),
            json!({"name": "test_tool"}),
            json!({"id": 1, "name": "test_tool", "arguments": {}}),
        ] {
            let error = serde_json::from_value::<ToolCall>(shape).unwrap_err();
            assert!(
                error.to_string().contains(r#"an optional string "id""#),
                "{error}"
            );
        }
    }

    #[test]
    fn new_ids_are_nine_alphanumeric_characters() {
        let call = ToolCall {
            id: None,
            name: "test_tool".to_string(),
            arguments: json!({}),
        };
        let [a, b] = [call.clone(), call].map(|call| call.with_new_id().id.unwrap());
        assert_ne!(a, b);
        for id in [a, b] {
            assert_eq!(id.len(), 9);
            assert!(id.chars().all(|c| c.is_ascii_alphanumeric()));
        }
    }
}
