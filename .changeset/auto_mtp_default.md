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

Models picked by `"auto"` now use multi-token-prediction (MTP) speculative decoding if their file includes MTP layers.

Set `k_max` to 0 in `MtpConfig` (`"mtp": false` in Godot) to turn it off. An `mtp` setting of your own still wins, and if MTP doesn't fit in memory, the chat runs without it.

`MtpConfig` now drafts one token at a time by default instead of three, because longer drafts can slow down prose. Pass `k_max=3` to get the old behavior.

Loading `"auto"` with a `draft_model_path` (`"draft_path"` in Godot) is now an error, because a draft has to match the model.
