---
section: fixed
bindings:
  godot: patch
  flutter: patch
---

On Intel Macs with an integrated GPU, the GPU's share of memory is no longer counted on top of the same RAM. It could make `"auto"` pick a model too big for the machine, and the context size check compare against the wrong memory.
