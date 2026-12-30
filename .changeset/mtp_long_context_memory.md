---
section: fixed
bindings:
  python: patch
  godot: patch
  flutter: patch
  kotlin: patch
  react-native: patch
  swift: patch
---

Chats with MTP now need much less GPU memory at long context sizes, on models with built-in MTP layers. For example, Qwen3.8-27B needs about 2.5 GB less with a context of 128k tokens.
