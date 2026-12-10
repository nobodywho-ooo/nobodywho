---
section: changed
bindings:
  python: patch
  godot: patch
  flutter: patch
  kotlin: patch
  react-native: patch
  swift: patch
---

On systems with both a discrete GPU and a capable integrated GPU sharing host RAM, models that overflow discrete VRAM now split across both GPUs (or run on the integrated GPU when the discrete GPU is busy), gated by a quick cached matmul benchmark against the CPU and capped by free host RAM.
