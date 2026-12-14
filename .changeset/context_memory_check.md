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

The memory check for the context size now works. It used to compare the KV cache against free GPU memory plus all of the machine's RAM, so it never failed, and a context too big for the device failed later inside llama.cpp, or pushed the system into swap, instead of returning `InsufficientMemory` with a context size that fits. It now checks each device's share of the cache against that device's free memory, leaving room for llama.cpp's compute buffers, including the MTP draft context's when MTP is on, and it estimates the cache size correctly for models like Qwen3 and Qwen3.5.
