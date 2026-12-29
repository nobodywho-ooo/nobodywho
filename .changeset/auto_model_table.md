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

`"auto"` picks from an updated list of models, so it may download a different one than before. Each model now needs enough memory for at least a 4096-token context as well as its weights. Devices with at least 14 GiB of usable memory get Qwen3.6 35B-A3B, a mixture-of-experts model that generates much faster than the Qwen3.6 27B and Gemma 4 12B it replaces.

On desktops, `"auto"` now goes by three quarters of the total RAM plus the free VRAM, instead of by all free memory, so other open apps no longer change which model it picks, unless they use VRAM. Phones still go by free memory.
