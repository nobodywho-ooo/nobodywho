---
section: changed
bindings:
  python: minor
  godot: minor
  flutter: minor
  kotlin: minor
  react-native: minor
  swift: minor
---

Sliding-window-attention models such as Gemma 3 and Gemma 4 now use a windowed KV cache that only stores entries inside each layer's attention window, instead of a full-size cache. This greatly reduces memory use on long contexts (about 4.8 GB saved at 24k tokens for Gemma 4 26B).

Because a windowed cache can't be truncated, new turns now rewind to a checkpoint like recurrent models already did. Multi-token-prediction speculative decoding and embeddings keep the full cache.