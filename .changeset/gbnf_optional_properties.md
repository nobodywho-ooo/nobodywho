---
section: fixed
bindings:
  python: patch
  flutter: patch
  godot: patch
  kotlin: patch
  react-native: patch
  swift: patch
---

JSON schemas whose properties are all optional no longer produce a grammar that can emit invalid JSON (a missing comma between properties), and property or `$defs` names containing characters such as `.` or non-ASCII letters no longer produce an invalid grammar.
