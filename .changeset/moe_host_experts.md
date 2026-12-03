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

Mixture-of-experts models that are too big for the GPU now run much faster. Their experts stay in system memory and everything else goes to the GPU, instead of offloading only as many whole layers as fit. For example, Gemma 4 26B-A4B on an 8 GB GPU generates 3.5x faster and reads prompts about 2x faster.
