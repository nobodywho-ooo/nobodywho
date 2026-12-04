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

A windowed cache can only be cut inside the window. When a chat is edited further back than that, nobodywho re-reads from a checkpoint or from the start instead of reusing the cache, which can make that one turn slower. Multi-token-prediction speculative decoding uses the windowed cache too; embeddings keep the full cache.