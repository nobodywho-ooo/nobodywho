---
section: added
bindings:
  python: minor
  godot: minor
  flutter: major
  kotlin: minor
  react-native: minor
  swift: major
---

Tool calls in the chat history now have an `id`, and tool messages a `tool_call_id` naming the call they answer. Ids in a history you pass in are kept. This also fixes Gemma 4 labelling the results of parallel calls to different tools with the wrong tool name.
