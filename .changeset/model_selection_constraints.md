---
section: added
bindings:
  python: minor
  godot: minor
  flutter: minor
  kotlin: minor
  react-native: minor
  swift: minor
---

`"auto"` now picks the smartest model that fits this device's memory and decodes at a usable speed, instead of choosing by free memory alone. It predicts each candidate's memory (from llama.cpp dry runs) and decode speed (from the device's memory bandwidth), plans from the device's capacity rather than what happens to be free, so the pick is the same on every launch, and gives the remaining memory to the context. Python adds `pick_model(min_decode_tok_s=..., min_ctx=..., max_bytes=..., max_fraction=..., reserve_bytes=...)`, which returns a `Selection` with the model, the context size, the predicted speed and the reason for the pick, and `detect_device()` / `Device(...)` to see or describe the device it plans for.
