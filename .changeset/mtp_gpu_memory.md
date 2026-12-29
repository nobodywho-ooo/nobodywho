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

Fixed a case where a chat with MTP could run out of GPU memory on its first message, when the model or its context only just fit on the GPU. Loading a model with MTP now leaves room for the memory MTP uses, and creating a chat with a context that is too big returns `InsufficientMemory`. Loading a model for image input also leaves room for the memory that processing images needs.
