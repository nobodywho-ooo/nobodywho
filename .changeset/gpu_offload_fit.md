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

Models that don't fit entirely in GPU memory now load. GPU offload used to fill all free VRAM with model weights, which left no room for the context, so a model slightly too big for the GPU (for example Gemma 4 12B on an 8 GB laptop GPU) failed with "Could not create context". Except on Android and the web, nobodywho now asks llama.cpp to fit the offload for a 4096-token context, leaving room for the KV cache and 512 MiB of VRAM free. Mixture-of-experts models such as Qwen3.6-35B-A3B keep their expert weights in RAM instead of moving whole layers there, which made them generate 1.4 to 2 times faster in our tests. Loading takes about a second longer for the fit.
