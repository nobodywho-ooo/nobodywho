---
section: fixed
bindings:
  python: patch
  flutter: patch
  godot: patch
  kotlin: patch
  react-native: patch
  swift: patch
---

Models that run entirely on the CPU (e.g. when VRAM is too small) no longer claim GPU memory for large batches.
