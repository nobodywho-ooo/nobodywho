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

Nix builds on x86_64 now enable `avx2`, `f16c`, and `bmi2` for `llama.cpp` (matching the `x86-64-v3` baseline used in CI builds), instead of falling back to AVX1-only CPU kernels.
