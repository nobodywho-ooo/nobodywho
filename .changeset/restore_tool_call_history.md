---
section: fixed
bindings:
  python: patch
  godot: patch
---

A chat history containing tool calls can now be passed back in as it was returned, for example to restore a saved conversation. It used to be rejected with a missing `name` error.
