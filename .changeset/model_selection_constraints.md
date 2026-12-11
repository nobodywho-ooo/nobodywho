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

`"auto"` now picks the smartest model that fits this device's memory and is predicted to decode at least 20 tokens per second (the fastest, when several are about as smart), instead of choosing by free memory alone. Memory comes from llama.cpp dry runs and speed from the device's memory bandwidth. The budget is a share of total RAM plus a discrete GPU's free VRAM, so on a desktop the pick doesn't change with what else is open. If no model meets the defaults, `"auto"` falls back to the least smart candidate, which is among the smallest. Python adds `pick_model(min_decode_tok_s=..., min_ctx=..., max_fraction=..., max_bytes=..., reserve_bytes=...)`, which returns a `Selection` with the model, the context size, the predicted speed and the reason for the pick, and `detect_device()` / `Device(...)` to see or describe the device it picks for.
