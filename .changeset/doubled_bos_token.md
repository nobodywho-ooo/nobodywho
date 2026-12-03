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

Chat prompts no longer start with two beginning-of-sequence (BOS) tokens for models whose chat template renders `bos_token` itself, such as Gemma. A doubled BOS could confuse these models and degrade output quality.
