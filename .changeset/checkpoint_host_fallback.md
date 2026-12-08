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

Models with recurrent layers (Qwen3.5 and newer) or a sliding window (Gemma) no longer crash when a context leaves too little GPU memory for a checkpoint of the conversation. llama.cpp aborts the process when it can't allocate a checkpoint on the GPU, so the checkpoint is now kept in RAM instead when the GPU has no room for it.
