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

`"auto"` now picks the smartest model that fits this device's memory and is predicted to decode at least 20 tokens per second (the fastest, when several are about as smart), instead of choosing by free memory alone. Memory comes from llama.cpp dry runs and speed from the device's memory bandwidth. The model may use the RAM the OS or driver allows (Metal's working-set limit on a Mac, the app's limit on a phone), or else 80% of total RAM, and a discrete GPU's free VRAM. RAM counts from the total, not what's free, so other open apps don't change the pick (free VRAM on a discrete GPU still does). The context grows into the memory left, up to 32768 tokens by default and the model's trained length. If no model meets the defaults, `"auto"` falls back to the largest model that fits. Python adds `pick_model(min_decode_tok_s=..., min_ctx=..., max_ctx=..., reserve_bytes=..., vram_reserve_bytes=...)`, which returns a `Selection` with the model, the context size, the predicted speed and the reason for the pick (`selection.load()` leaves room on the GPU for that context and the VRAM reserve), and `detect_device()` / `Device(...)` to see or describe the device it picks for.
