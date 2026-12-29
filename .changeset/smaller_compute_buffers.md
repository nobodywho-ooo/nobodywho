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

Chats now use several hundred MB less GPU memory, or up to about 1.5 GB less with MTP, because llama.cpp no longer reserves room for results that are never read. Models that don't fully fit on the GPU can place more layers there.
