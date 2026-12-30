library;

import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

export 'src/rust/lib.dart'
    hide
        RustChat, // Users should use Chat
        RustTokenStream, // Users should use TokenStream
        RustTool, // Users should use Tool
        RustSpeechToText, // Users should use SpeechToText
        RustSpeechToTextStream, // Users should use SpeechToTextStream
        RustVoiceActivityDetection, // Users should use VoiceActivityDetection
        newToolImpl, // Internal helper
        noopOnDownloadProgress, // Internal default for onDownloadProgress parameters
        SamplerPresets; // Users should use the hand-written SamplerPresets wrapper
export 'src/rust/frb_generated.dart' show NobodyWho;

import 'src/rust/lib.dart' as nobodywho;

/// A part of a multimodal prompt.
sealed class PromptPart {
  const PromptPart();
}

/// A text part of a prompt.
final class TextPart extends PromptPart {
  final String text;
  const TextPart(this.text);
}

/// An image part of a prompt, identified by file path.
final class ImagePart extends PromptPart {
  final String path;
  const ImagePart(this.path);
}

/// An audio part of a prompt, identified by file path.
final class AudioPart extends PromptPart {
  final String path;
  const AudioPart(this.path);
}

/// A multimodal prompt consisting of one or more [PromptPart]s (text, images, and/or audio).
///
/// Example:
/// ```dart
/// final prompt = Prompt([TextPart("Describe this image:"), ImagePart("/path/to/img.jpg")]);
/// final stream = await chat.askWithPrompt(prompt);
/// ```
class Prompt {
  final List<PromptPart> parts;
  final String? _jsonString;

  const Prompt(this.parts) : _jsonString = null;

  Prompt._json(this._jsonString) : parts = const [];

  /// Convenience factory for text-only prompts.
  factory Prompt.text(String text) => Prompt([TextPart(text)]);

  /// Create a prompt from a native Dart object (Map, List, or any JSON-encodable value).
  ///
  /// The value is serialized to JSON and passed to the model as structured content,
  /// so the chat template receives it as an object rather than a plain string.
  ///
  /// Example:
  /// ```dart
  /// final prompt = Prompt.fromJson([{"type": "text", "source_lang_code": "en", "target_lang_code": "da", "text": "Hello"}]);
  /// ```
  factory Prompt.fromJson(dynamic data) => Prompt._json(jsonEncode(data));
}

List<nobodywho.ContentPart> _convertPromptParts(List<PromptPart> parts) {
  return parts.map((p) => switch (p) {
    TextPart(:final text) => nobodywho.ContentPart.text(text: text),
    ImagePart(:final path) => nobodywho.ContentPart.image(path: path),
    AudioPart(:final path) => nobodywho.ContentPart.audio(path: path),
  }).toList();
}

/// Text-only message content. Dart has no implicit conversion from `String`,
/// so these keep the common case short.
nobodywho.MessageContent textContent(String text) =>
    nobodywho.MessageContent.text(text: text);

/// Message content interleaving text and media.
nobodywho.MessageContent partsContent(List<PromptPart> parts) =>
    nobodywho.MessageContent.parts(parts: _convertPromptParts(parts));

/// A text-only user message.
nobodywho.Message userMessage(String text) =>
    nobodywho.Message.user(content: textContent(text));

/// A text-only assistant message.
nobodywho.Message assistantMessage(String text, {List<nobodywho.ToolCall>? toolCalls}) =>
    nobodywho.Message.assistant(content: textContent(text), toolCalls: toolCalls);

/// A text-only system message.
nobodywho.Message systemMessage(String text) =>
    nobodywho.Message.system(content: textContent(text));

/// A tool-response message.
nobodywho.Message toolMessage(String name, String text, {String? toolCallId}) =>
    nobodywho.Message.tool(name: name, content: textContent(text), toolCallId: toolCallId);

extension MessageContentText on nobodywho.MessageContent {
  /// This content as text.
  ///
  /// Media parts are left out, so for content that interleaves text and media
  /// this is only the text around it — switch on the content itself when the
  /// media matters.
  String get text => switch (this) {
    nobodywho.MessageContent_Text(:final text) => text,
    nobodywho.MessageContent_Json(:final json) => json,
    nobodywho.MessageContent_Parts(:final parts) => parts
        .whereType<nobodywho.ContentPart_Text>()
        .map((part) => part.text)
        .join(),
  };
}

/// Converts JSON-decoded data to properly typed Dart values based on a JSON schema.
/// Handles primitives, nested Lists (up to 3 levels), Sets, and Maps.
/// Uses explicit casts at every level to ensure proper Dart types.
dynamic jsonConversion(Map<String, dynamic> schema, dynamic json) {
  final t1 = schema["type"] as String;
  final u1 = schema["uniqueItems"] == true || schema["uniqueItems"] == "true";

  // Primitives
  if (t1 == "integer") return (json as num).toInt();
  if (t1 == "number") return (json as num).toDouble();
  if (t1 == "string") return json as String;
  if (t1 == "boolean") return json as bool;

  // Arrays (List or Set)
  if (t1 == "array") {
    final s2 = schema["items"] as Map<String, dynamic>;
    final t2 = s2["type"] as String;
    final u2 = s2["uniqueItems"] == true || s2["uniqueItems"] == "true";

    // List/Set of primitives
    if (t2 == "integer") {
      return u1 ? (json as List).cast<int>().toSet() : (json as List).cast<int>().toList();
    }
    if (t2 == "number") {
      return u1
          ? (json as List).map((e) => (e as num).toDouble()).toSet()
          : (json as List).map((e) => (e as num).toDouble()).toList();
    }
    if (t2 == "string") {
      return u1 ? (json as List).cast<String>().toSet() : (json as List).cast<String>().toList();
    }
    if (t2 == "boolean") {
      return u1 ? (json as List).cast<bool>().toSet() : (json as List).cast<bool>().toList();
    }

    // List/Set of Arrays (level 2)
    if (t2 == "array") {
      final s3 = s2["items"] as Map<String, dynamic>;
      final t3 = s3["type"] as String;
      final u3 = s3["uniqueItems"] == true || s3["uniqueItems"] == "true";

      // List/Set of List/Set of primitives
      if (t3 == "integer") {
        if (u1 && u2) return (json as List).map((e) => (e as List).cast<int>().toSet()).toSet();
        if (u1 && !u2) return (json as List).map((e) => (e as List).cast<int>().toList()).toSet();
        if (!u1 && u2) return (json as List).map((e) => (e as List).cast<int>().toSet()).toList();
        return (json as List).map((e) => (e as List).cast<int>().toList()).toList();
      }
      if (t3 == "number") {
        if (u1 && u2) return (json as List).map((e) => (e as List).map((x) => (x as num).toDouble()).toSet()).toSet();
        if (u1 && !u2) return (json as List).map((e) => (e as List).map((x) => (x as num).toDouble()).toList()).toSet();
        if (!u1 && u2) return (json as List).map((e) => (e as List).map((x) => (x as num).toDouble()).toSet()).toList();
        return (json as List).map((e) => (e as List).map((x) => (x as num).toDouble()).toList()).toList();
      }
      if (t3 == "string") {
        if (u1 && u2) return (json as List).map((e) => (e as List).cast<String>().toSet()).toSet();
        if (u1 && !u2) return (json as List).map((e) => (e as List).cast<String>().toList()).toSet();
        if (!u1 && u2) return (json as List).map((e) => (e as List).cast<String>().toSet()).toList();
        return (json as List).map((e) => (e as List).cast<String>().toList()).toList();
      }
      if (t3 == "boolean") {
        if (u1 && u2) return (json as List).map((e) => (e as List).cast<bool>().toSet()).toSet();
        if (u1 && !u2) return (json as List).map((e) => (e as List).cast<bool>().toList()).toSet();
        if (!u1 && u2) return (json as List).map((e) => (e as List).cast<bool>().toSet()).toList();
        return (json as List).map((e) => (e as List).cast<bool>().toList()).toList();
      }

      // List/Set of List/Set of Arrays (level 3)
      if (t3 == "array") {
        final s4 = s3["items"] as Map<String, dynamic>;
        final t4 = s4["type"] as String;

        if (t4 == "integer") {
          if (!u1 && !u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<int>().toList()).toList()).toList();
          if (!u1 && !u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<int>().toSet()).toList()).toList();
          if (!u1 && u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<int>().toList()).toSet()).toList();
          if (!u1 && u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<int>().toSet()).toSet()).toList();
          if (u1 && !u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<int>().toList()).toList()).toSet();
          if (u1 && !u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<int>().toSet()).toList()).toSet();
          if (u1 && u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<int>().toList()).toSet()).toSet();
          if (u1 && u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<int>().toSet()).toSet()).toSet();
        }
        if (t4 == "number") {
          if (!u1 && !u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).map((x) => (x as num).toDouble()).toList()).toList()).toList();
          if (!u1 && !u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).map((x) => (x as num).toDouble()).toSet()).toList()).toList();
          if (!u1 && u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).map((x) => (x as num).toDouble()).toList()).toSet()).toList();
          if (!u1 && u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).map((x) => (x as num).toDouble()).toSet()).toSet()).toList();
          if (u1 && !u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).map((x) => (x as num).toDouble()).toList()).toList()).toSet();
          if (u1 && !u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).map((x) => (x as num).toDouble()).toSet()).toList()).toSet();
          if (u1 && u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).map((x) => (x as num).toDouble()).toList()).toSet()).toSet();
          if (u1 && u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).map((x) => (x as num).toDouble()).toSet()).toSet()).toSet();
        }
        if (t4 == "string") {
          if (!u1 && !u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<String>().toList()).toList()).toList();
          if (!u1 && !u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<String>().toSet()).toList()).toList();
          if (!u1 && u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<String>().toList()).toSet()).toList();
          if (!u1 && u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<String>().toSet()).toSet()).toList();
          if (u1 && !u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<String>().toList()).toList()).toSet();
          if (u1 && !u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<String>().toSet()).toList()).toSet();
          if (u1 && u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<String>().toList()).toSet()).toSet();
          if (u1 && u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<String>().toSet()).toSet()).toSet();
        }
        if (t4 == "boolean") {
          if (!u1 && !u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<bool>().toList()).toList()).toList();
          if (!u1 && !u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<bool>().toSet()).toList()).toList();
          if (!u1 && u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<bool>().toList()).toSet()).toList();
          if (!u1 && u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<bool>().toSet()).toSet()).toList();
          if (u1 && !u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<bool>().toList()).toList()).toSet();
          if (u1 && !u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<bool>().toSet()).toList()).toSet();
          if (u1 && u2 && !u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<bool>().toList()).toSet()).toSet();
          if (u1 && u2 && u3) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as List).cast<bool>().toSet()).toSet()).toSet();
        }
      }

      // List/Set of List/Set of Map (level 3)
      if (t3 == "object") {
        final a3 = s3["additionalProperties"] as Map<String, dynamic>;
        final t4 = a3["type"] as String;

        if (t4 == "integer") {
          if (!u1 && !u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, int>()).toList()).toList();
          if (!u1 && u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, int>()).toSet()).toList();
          if (u1 && !u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, int>()).toList()).toSet();
          if (u1 && u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, int>()).toSet()).toSet();
        }
        if (t4 == "number") {
          if (!u1 && !u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).map((k, v) => MapEntry(k as String, (v as num).toDouble()))).toList()).toList();
          if (!u1 && u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).map((k, v) => MapEntry(k as String, (v as num).toDouble()))).toSet()).toList();
          if (u1 && !u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).map((k, v) => MapEntry(k as String, (v as num).toDouble()))).toList()).toSet();
          if (u1 && u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).map((k, v) => MapEntry(k as String, (v as num).toDouble()))).toSet()).toSet();
        }
        if (t4 == "string") {
          if (!u1 && !u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, String>()).toList()).toList();
          if (!u1 && u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, String>()).toSet()).toList();
          if (u1 && !u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, String>()).toList()).toSet();
          if (u1 && u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, String>()).toSet()).toSet();
        }
        if (t4 == "boolean") {
          if (!u1 && !u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, bool>()).toList()).toList();
          if (!u1 && u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, bool>()).toSet()).toList();
          if (u1 && !u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, bool>()).toList()).toSet();
          if (u1 && u2) return (json as List).map((e1) => (e1 as List).map((e2) => (e2 as Map).cast<String, bool>()).toSet()).toSet();
        }
      }
    }

    // List/Set of Map (level 2)
    if (t2 == "object") {
      final a2 = s2["additionalProperties"] as Map<String, dynamic>;
      final t3 = a2["type"] as String;

      // List/Set of Map<String, primitive>
      if (t3 == "integer") {
        return u1
            ? (json as List).map((e) => (e as Map).cast<String, int>()).toSet()
            : (json as List).map((e) => (e as Map).cast<String, int>()).toList();
      }
      if (t3 == "number") {
        return u1
            ? (json as List).map((e) => (e as Map).map((k, v) => MapEntry(k as String, (v as num).toDouble()))).toSet()
            : (json as List).map((e) => (e as Map).map((k, v) => MapEntry(k as String, (v as num).toDouble()))).toList();
      }
      if (t3 == "string") {
        return u1
            ? (json as List).map((e) => (e as Map).cast<String, String>()).toSet()
            : (json as List).map((e) => (e as Map).cast<String, String>()).toList();
      }
      if (t3 == "boolean") {
        return u1
            ? (json as List).map((e) => (e as Map).cast<String, bool>()).toSet()
            : (json as List).map((e) => (e as Map).cast<String, bool>()).toList();
      }

      // List/Set of Map<String, List/Set> (level 3)
      if (t3 == "array") {
        final s4 = a2["items"] as Map<String, dynamic>;
        final t4 = s4["type"] as String;
        final u4 = s4["uniqueItems"] == true || s4["uniqueItems"] == "true";

        if (t4 == "integer") {
          if (!u1 && !u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<int>().toList()))).toList();
          if (!u1 && u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<int>().toSet()))).toList();
          if (u1 && !u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<int>().toList()))).toSet();
          if (u1 && u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<int>().toSet()))).toSet();
        }
        if (t4 == "number") {
          if (!u1 && !u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).map((x) => (x as num).toDouble()).toList()))).toList();
          if (!u1 && u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).map((x) => (x as num).toDouble()).toSet()))).toList();
          if (u1 && !u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).map((x) => (x as num).toDouble()).toList()))).toSet();
          if (u1 && u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).map((x) => (x as num).toDouble()).toSet()))).toSet();
        }
        if (t4 == "string") {
          if (!u1 && !u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<String>().toList()))).toList();
          if (!u1 && u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<String>().toSet()))).toList();
          if (u1 && !u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<String>().toList()))).toSet();
          if (u1 && u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<String>().toSet()))).toSet();
        }
        if (t4 == "boolean") {
          if (!u1 && !u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<bool>().toList()))).toList();
          if (!u1 && u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<bool>().toSet()))).toList();
          if (u1 && !u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<bool>().toList()))).toSet();
          if (u1 && u4) return (json as List).map((e1) => (e1 as Map).map((k, v) => MapEntry(k as String, (v as List).cast<bool>().toSet()))).toSet();
        }
      }
    }
  }

  // Objects (Map)
  if (t1 == "object") {
    final a1 = schema["additionalProperties"] as Map<String, dynamic>;
    final t2 = a1["type"] as String;

    // Map<String, primitive>
    if (t2 == "integer") return (json as Map).cast<String, int>();
    if (t2 == "number") return (json as Map).map((k, v) => MapEntry(k as String, (v as num).toDouble()));
    if (t2 == "string") return (json as Map).cast<String, String>();
    if (t2 == "boolean") return (json as Map).cast<String, bool>();

    // Map<String, List/Set>
    if (t2 == "array") {
      final s3 = a1["items"] as Map<String, dynamic>;
      final t3 = s3["type"] as String;
      final u3 = s3["uniqueItems"] == true || s3["uniqueItems"] == "true";

      if (t3 == "integer") {
        return u3
            ? (json as Map).map((k, v) => MapEntry(k as String, (v as List).cast<int>().toSet()))
            : (json as Map).map((k, v) => MapEntry(k as String, (v as List).cast<int>().toList()));
      }
      if (t3 == "number") {
        return u3
            ? (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((x) => (x as num).toDouble()).toSet()))
            : (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((x) => (x as num).toDouble()).toList()));
      }
      if (t3 == "string") {
        return u3
            ? (json as Map).map((k, v) => MapEntry(k as String, (v as List).cast<String>().toSet()))
            : (json as Map).map((k, v) => MapEntry(k as String, (v as List).cast<String>().toList()));
      }
      if (t3 == "boolean") {
        return u3
            ? (json as Map).map((k, v) => MapEntry(k as String, (v as List).cast<bool>().toSet()))
            : (json as Map).map((k, v) => MapEntry(k as String, (v as List).cast<bool>().toList()));
      }

      // Map<String, List/Set of List/Set> (level 3)
      if (t3 == "array") {
        final s4 = s3["items"] as Map<String, dynamic>;
        final t4 = s4["type"] as String;
        final u4 = s4["uniqueItems"] == true || s4["uniqueItems"] == "true";

        if (t4 == "integer") {
          if (!u3 && !u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<int>().toList()).toList()));
          if (!u3 && u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<int>().toSet()).toList()));
          if (u3 && !u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<int>().toList()).toSet()));
          if (u3 && u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<int>().toSet()).toSet()));
        }
        if (t4 == "number") {
          if (!u3 && !u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).map((x) => (x as num).toDouble()).toList()).toList()));
          if (!u3 && u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).map((x) => (x as num).toDouble()).toSet()).toList()));
          if (u3 && !u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).map((x) => (x as num).toDouble()).toList()).toSet()));
          if (u3 && u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).map((x) => (x as num).toDouble()).toSet()).toSet()));
        }
        if (t4 == "string") {
          if (!u3 && !u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<String>().toList()).toList()));
          if (!u3 && u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<String>().toSet()).toList()));
          if (u3 && !u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<String>().toList()).toSet()));
          if (u3 && u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<String>().toSet()).toSet()));
        }
        if (t4 == "boolean") {
          if (!u3 && !u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<bool>().toList()).toList()));
          if (!u3 && u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<bool>().toSet()).toList()));
          if (u3 && !u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<bool>().toList()).toSet()));
          if (u3 && u4) return (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as List).cast<bool>().toSet()).toSet()));
        }
      }

      // Map<String, List/Set of Map> (level 3)
      if (t3 == "object") {
        final a4 = s3["additionalProperties"] as Map<String, dynamic>;
        final t4 = a4["type"] as String;

        if (t4 == "integer") {
          return u3
              ? (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as Map).cast<String, int>()).toSet()))
              : (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as Map).cast<String, int>()).toList()));
        }
        if (t4 == "number") {
          return u3
              ? (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as Map).map((k2, v2) => MapEntry(k2 as String, (v2 as num).toDouble()))).toSet()))
              : (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as Map).map((k2, v2) => MapEntry(k2 as String, (v2 as num).toDouble()))).toList()));
        }
        if (t4 == "string") {
          return u3
              ? (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as Map).cast<String, String>()).toSet()))
              : (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as Map).cast<String, String>()).toList()));
        }
        if (t4 == "boolean") {
          return u3
              ? (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as Map).cast<String, bool>()).toSet()))
              : (json as Map).map((k, v) => MapEntry(k as String, (v as List).map((e) => (e as Map).cast<String, bool>()).toList()));
        }
      }
    }

    // Map<String, Map>
    if (t2 == "object") {
      final a3 = a1["additionalProperties"] as Map<String, dynamic>;
      final t3 = a3["type"] as String;

      if (t3 == "integer") return (json as Map).map((k, v) => MapEntry(k as String, (v as Map).cast<String, int>()));
      if (t3 == "number") return (json as Map).map((k, v) => MapEntry(k as String, (v as Map).map((k2, v2) => MapEntry(k2 as String, (v2 as num).toDouble()))));
      if (t3 == "string") return (json as Map).map((k, v) => MapEntry(k as String, (v as Map).cast<String, String>()));
      if (t3 == "boolean") return (json as Map).map((k, v) => MapEntry(k as String, (v as Map).cast<String, bool>()));
    }
  }

  // Fallback
  return json;
}


// Wrapper for the RustTool class. We wrap RustTool so the API for constructing a tool
// is simply passing the arguments to a constructor.
class Tool {
  final nobodywho.RustTool _tool;

  /// Private constructor
  Tool._(this._tool);

  /// Create a tool from a Dart function.
  factory Tool({
    required Function function,
    required String name,
    required String description,
    Map<String, String> parameterDescriptions = const <String, String>{},
  }) {
    // Wrapper needs to be written in Dart to access `function.runtimeType`
    // and to deal with dynamic function parameters


    // Schema will be populated after newToolImpl returns.
    // NOTE: Dart closures capture variables by reference, not by value.
    // When wrappedFunction is defined below, schema is null. But wrappedFunction
    // isn't called until later (when the LLM invokes the tool). By that time,
    // the assignment after newToolImpl has already happened, so the closure
    // sees the populated schema value.
    Map<String, dynamic>? schema;


    // Make it a String -> Future<String> function
    final wrappedFunction = (String jsonString) async {
      // Decode the input string as json
      Map<String, dynamic> jsonMap = json.decode(jsonString);
      // Make it a map of symbols, to make Function.apply happy

      Map<Symbol, dynamic> namedParams = Map.fromEntries(
        jsonMap.entries.map((e) => MapEntry(Symbol(e.key), jsonConversion(schema!["properties"][e.key], e.value))),
      );

      // Call the function and catch any errors
      try {
        final result = Function.apply(function, [], namedParams);

        // Handle async tools and return
        if (result is Future) {
          return (await result).toString();
        } else {
          return result.toString();
        }
      } catch (e) {
        return "Error: $e";
      }
    };

    final tool = nobodywho.newToolImpl(
      function: wrappedFunction,
      name: name,
      description: description,
      runtimeType: function.runtimeType.toString(),
      parameterDescriptions : parameterDescriptions,
    );

    // Get the schema from the tool for runtime type conversion.
    // This assignment happens before wrappedFunction is ever called.
    schema = json.decode(tool.getSchemaJson()) as Map<String, dynamic>;


    return Tool._(tool);
  }

  /// Creates a built-in tool that lets the LLM run sandboxed Python code.
  ///
  /// The model can call this tool to execute self-contained Python snippets via
  /// the Monty interpreter. No filesystem, network, or environment variable
  /// access is permitted.
  ///
  /// - [maxDuration]: Maximum wall-clock time a snippet may run.
  /// - [maxMemoryBytes]: Maximum bytes of memory a snippet may allocate.
  /// - [maxRecursionDepth]: Maximum call-stack depth.
  factory Tool.python({
    Duration? maxDuration,
    int? maxMemoryBytes,
    int? maxRecursionDepth,
  }) {
    final rustTool = nobodywho.newPythonTool(
      maxDurationSecs: maxDuration != null ? BigInt.from(maxDuration.inSeconds) : null,
      maxMemoryBytes: maxMemoryBytes != null ? BigInt.from(maxMemoryBytes) : null,
      maxRecursionDepth: maxRecursionDepth != null ? BigInt.from(maxRecursionDepth) : null,
    );
    return Tool._(rustTool);
  }

  /// Creates a built-in tool that lets the LLM run sandboxed bash commands.
  ///
  /// The model can call this tool to execute self-contained bash snippets
  /// in an in-memory filesystem. No network, host filesystem, or environment
  /// variable access is permitted.
  ///
  /// - [maxCommands]: Maximum number of commands the snippet may execute.
  factory Tool.bash({
    int? maxCommands,
  }) {
    final rustTool = nobodywho.newBashTool(
      maxCommands: maxCommands != null ? BigInt.from(maxCommands) : null,
    );
    return Tool._(rustTool);
  }

  /// Internal getter for Chat to access the underlying tool
  nobodywho.RustTool get _internalTool => _tool;
}

/// A stream of response tokens from the model.
/// Implements [Stream<String>] so it can be used with `await for`.
class TokenStream extends Stream<String> {
  final nobodywho.RustTokenStream _tokenStream;

  TokenStream._(this._tokenStream);

  @override
  StreamSubscription<String> listen(
    void Function(String event)? onData, {
    Function? onError,
    void Function()? onDone,
    bool? cancelOnError,
  }) {
    return _generateStream().listen(
      onData,
      onError: onError,
      onDone: onDone,
      cancelOnError: cancelOnError,
    );
  }

  Stream<String> _generateStream() async* {
    while (true) {
      final token = await _tokenStream.nextToken();
      if (token == null) break;
      yield token;
    }
  }

  /// Wait for the complete response and return it as a single string.
  Future<String> completed() => _tokenStream.completed();
}

/// Lets `await chat.ask("...").completed()` be written without first awaiting
/// the [TokenStream] itself.
extension FutureTokenStream on Future<TokenStream> {
  /// Wait for the response to start, then for the complete response.
  Future<String> completed() async => (await this).completed();
}

// Wrapper for the RustChat class. This is necessary to use the functionality
// gained by wrapping RustTool and RustTokenStream.
class Chat {
  final nobodywho.RustChat _chat;

  /// Private constructor for wrapping an existing Chat
  Chat._(this._chat);

  /// Create chat from existing model.
  ///
  /// For vision/multimodal models, the model should be loaded with image ingestion enabled:
  /// ```dart
  /// final model = Model.load("model.gguf", projectionModelPath: "mmproj.gguf");
  /// final chat = Chat(model: model);
  /// ```
  /// [threadCount] is the number of CPU threads used for inference. Leave it null to
  /// detect the device's physical core count (performance cores only, on Apple silicon) —
  /// hyperthreads and efficiency cores make inference slower, not faster. Lower it to leave
  /// CPU headroom for the rest of the app.
  ///
  /// [contextShift] sets how old turns are forgotten when the context is full. Leave it
  /// null for the defaults, or pass `ContextShiftOptions(enabled: false)` to disable it.
  factory Chat({
    required nobodywho.Model model,
    String? systemPrompt,
    int contextSize = 4096,
    bool? allowThinking = null,
    Map<String,bool> templateVariables = const {},
    List<Tool> tools = const [],
    nobodywho.SamplerConfig? sampler,
    nobodywho.MtpConfig? mtp,
    int? threadCount,
    nobodywho.ContextShiftOptions? contextShift,
  }) {
    final chat = nobodywho.RustChat(
      model: model,
      systemPrompt: systemPrompt,
      contextSize: contextSize,
      templateVariables: templateVariables,
      allowThinking: allowThinking,
      tools: tools.map((t) => t._internalTool).toList(),
      sampler: sampler,
      mtp: mtp,
      threadCount: threadCount,
      contextShift: contextShift,
    );
    return Chat._(chat);
  }

  /// Create chat directly from a model path.
  ///
  /// [projectionModelPath] is an optional path to a `.mmproj` projection model file,
  /// required for vision/multimodal models (e.g. LLaVA, Qwen-VL).
  ///
  /// [onDownloadProgress] is invoked while a remote model is being downloaded
  /// (HuggingFace or HTTPS URLs). It receives `(downloadedBytes, totalBytes)`
  /// and is throttled in Rust to roughly 10 Hz, with mandatory emits on the
  /// first chunk, on a new file (e.g. mmproj following the model), and on
  /// completion. It is not invoked for cached/local files. The callback may
  /// be sync or async; awaiting slow work inside it will stall the download
  /// thread.
  ///
  /// [threadCount] is the number of CPU threads used for inference. Leave it null to
  /// detect the device's physical core count (performance cores only, on Apple silicon) —
  /// hyperthreads and efficiency cores make inference slower, not faster. Lower it to leave
  /// CPU headroom for the rest of the app.
  ///
  /// [contextShift] sets how old turns are forgotten when the context is full. Leave it
  /// null for the defaults, or pass `ContextShiftOptions(enabled: false)` to disable it.
  static Future<Chat> fromPath({
    required String modelPath,
    String? projectionModelPath,
    String? draftModelPath,
    String? systemPrompt,
    int contextSize = 4096,
    bool? allowThinking = null,
    Map<String,bool> templateVariables = const {},
    List<Tool> tools = const [],
    nobodywho.SamplerConfig? sampler,
    bool useGpu = true,
    nobodywho.MtpConfig? mtp,
    int? threadCount,
    nobodywho.ContextShiftOptions? contextShift,
    FutureOr<void> Function(int downloaded, int total) onDownloadProgress =
        nobodywho.noopOnDownloadProgress,
  }) async {
    final chat = await nobodywho.RustChat.fromPath(
      modelPath: modelPath,
      onDownloadProgress: onDownloadProgress,
      projectionModelPath: projectionModelPath,
      draftModelPath: draftModelPath,
      systemPrompt: systemPrompt,
      contextSize: contextSize,
      allowThinking: allowThinking,
      templateVariables: templateVariables,
      tools: tools.map((t) => t._internalTool).toList(),
      sampler: sampler,
      useGpu: useGpu,
      mtp: mtp,
      threadCount: threadCount,
      contextShift: contextShift,
    );
    return Chat._(chat);
  }

  /// Ask with a text and get a stream of response tokens.
  ///
  /// Completes after prefilling the context, or throws if prefill fails.
  ///
  /// ```dart
  /// await chat.ask("Hello!")
  /// ```
  Future<TokenStream> ask(String message) async {
    return TokenStream._(await _chat.ask(message));
  }

  /// Ask with a text or a multimodal prompt (text and/or images) and get a stream of
  /// response tokens.
  ///
  /// ```dart
  /// await chat.askWithPrompt(Prompt([TextPart("Describe this image"), ImagePart("photo.jpg")]))
  /// ```
  Future<TokenStream> askWithPrompt(Prompt prompt) async {
    if (prompt._jsonString case final json?) {
      return TokenStream._(await _chat.askWithJsonPrompt(json: json));
    }
    return TokenStream._(
      await _chat.askWithPrompt(parts: _convertPromptParts(prompt.parts)),
    );
  }


  /// Answer a full list of messages, replacing the chat history.
  ///
  /// The list is the whole conversation, used as given: it must be non-empty and
  /// end in a user or tool message. A leading system message sets the chat's system
  /// prompt; leave it out and the prompt already on the chat is kept. A later one
  /// stays in the history, for the chat template to render in place. The response
  /// is appended, and the next `ask` continues from there.
  ///
  /// The named arguments follow the same rule for the chat's other settings:
  /// what you pass stays set, what you leave out is kept.
  ///
  /// Completes after prefilling the context, or throws if the message list is
  /// invalid or prefill fails.
  ///
  /// ```dart
  /// await chat.complete([
  ///   userMessage("Who first walked on the moon?"),
  ///   assistantMessage("Neil Armstrong."),
  ///   userMessage("Which year?"),
  /// ], templateVariables: {"enable_thinking": false})
  /// ```
  Future<TokenStream> complete(
    List<nobodywho.Message> messages, {
    nobodywho.SamplerConfig? sampler,
    Map<String, bool>? templateVariables,
    List<Tool>? tools,
  }) async {
    return TokenStream._(await _chat.complete(
      messages: messages,
      sampler: sampler,
      templateVariables: templateVariables,
      tools: tools?.map((t) => t._internalTool).toList(),
    ));
  }

  /// Get the chat history.
  Future<List<nobodywho.Message>> getChatHistory() => _chat.getChatHistory();

  /// Set the chat history.
  Future<void> setChatHistory(List<nobodywho.Message> messages) =>
      _chat.setChatHistory(messages: messages);

  /// Reset the chat history.
  Future<void> resetHistory() => _chat.resetHistory();

  /// Reset the context with a new system prompt and tools.
  Future<void> resetContext({
    required String? systemPrompt,
    required List<Tool> tools,
  }) => _chat.resetContext(
    systemPrompt: systemPrompt,
    tools: tools.map((t) => t._internalTool).toList(),
  );

  /// Set whether thinking/reasoning is allowed.
  @Deprecated('Use setTemplateVariable("enable_thinking", value) instead')
  Future<void> setAllowThinking(bool allowThinking) =>
      _chat.setAllowThinking(allowThinking: allowThinking);

  /// Set the sampler configuration.
  Future<void> setSamplerConfig(nobodywho.SamplerConfig samplerConfig) =>
      _chat.setSamplerConfig(samplerConfig: samplerConfig);

  /// Get the current sampler configuration.
  Future<nobodywho.SamplerConfig> getSamplerConfig() =>
      _chat.getSamplerConfig();

  /// Set the system prompt.
  Future<void> setSystemPrompt(String? systemPrompt) =>
      _chat.setSystemPrompt(systemPrompt: systemPrompt);

  /// Get the current system prompt.
  Future<String?> getSystemPrompt() => _chat.getSystemPrompt();

  /// Set how old turns are forgotten when the context is full.
  Future<void> setContextShift(nobodywho.ContextShiftOptions options) =>
      _chat.setContextShift(options: options);

  /// Set the available tools.
  Future<void> setTools(List<Tool> tools) =>
      _chat.setTools(tools: tools.map((t) => t._internalTool).toList());

  Future<void> setTemplateVariable(String name, bool value) =>
      _chat.setTemplateVariable(name: name, value: value);

  Future<void> setTemplateVariables(Map<String,bool> variables) =>
      _chat.setTemplateVariables(variables: variables);

  Future<Map<String,bool>> getTemplateVariables() => _chat.getTemplateVariables();

  /// Tokenize a string and return the token IDs.
  Future<List<int?>> tokenize(String message) => _chat.tokenize(message: message);

  /// Tokenize a prompt with mixed content (text, images, audio) and return the token IDs.
  Future<List<int?>> tokenizeWithPrompt(List<PromptPart> parts) =>
      _chat.tokenizeWithPrompt(parts: _convertPromptParts(parts));

  /// Get token usage statistics for the current context.
  Future<nobodywho.ChatStats> getStats() => _chat.getStats();

  Future<double?> mtpAcceptanceRate() => _chat.mtpAcceptanceRate();

  /// Stop the current generation.
  void stopGeneration() => _chat.stopGeneration();
}

/// A stream of transcript tokens returned by [SpeechToText.transcribeFile] and [SpeechToText.transcribePcm].
/// Implements [Stream<String>] so it can be used with `await for`.
class SpeechToTextStream extends Stream<String> {
  final nobodywho.RustSpeechToTextStream _sttStream;

  SpeechToTextStream._(this._sttStream);

  @override
  StreamSubscription<String> listen(
    void Function(String event)? onData, {
    Function? onError,
    void Function()? onDone,
    bool? cancelOnError,
  }) {
    return _generateStream().listen(
      onData,
      onError: onError,
      onDone: onDone,
      cancelOnError: cancelOnError,
    );
  }

  Stream<String> _generateStream() async* {
    while (true) {
      final token = await _sttStream.nextToken();
      if (token == null) break;
      yield token;
    }
  }

  /// Wait for the complete transcript and return it as a single string.
  Future<String> completed() => _sttStream.completed();
}

// Wrapper for the RustSpeechToText class, mirroring Chat/TokenStream for a consistent public API.
class SpeechToText {
  final nobodywho.RustSpeechToText _stt;

  SpeechToText._(this._stt);

  /// Load an SpeechToText handle.
  ///
  /// [source] — HuggingFace repo (`hf://owner/repo`, e.g. `"hf://onnx-community/whisper-base"`) or local dir.
  /// [language] — ISO 639-1 code (e.g. `"en"`); omit for auto-detect.
  /// [quantization] — ONNX precision variant to download and load: one of
  /// `"default"`, `"fp16"`, `"int8"`, `"uint8"`, `"bnb4"`, `"q4"`, `"q4f16"`, `"quantized"`; omit to use `"default"`.
  static Future<SpeechToText> load({
    required String source,
    String? language,
    String? quantization,
  }) async {
    final stt = await nobodywho.RustSpeechToText.load(
      source: source,
      language: language,
      quantization: quantization,
    );
    return SpeechToText._(stt);
  }

  /// Transcribe an audio file (WAV / MP3 / FLAC).
  SpeechToTextStream transcribeFile(String path) =>
      SpeechToTextStream._(_stt.transcribeFile(path: path));

  /// Transcribe raw i16 PCM samples (e.g. from a microphone stream).
  /// [sampleRate] is the capture rate in Hz; resampled to 16 kHz internally.
  SpeechToTextStream transcribePcm(List<int> samples, int sampleRate) =>
      SpeechToTextStream._(_stt.transcribePcm(samples: samples, sampleRate: sampleRate));
}

/// Voice activity detection from live, streaming audio, backed by Silero VAD.
///
/// Feed each newest chunk to [push] as it arrives — [VoiceActivityDetection] buffers the current
/// turn internally, seeded with a small pre-roll so the confirmed speech
/// isn't clipped at the start. Once [push] returns [VoiceActivityDetectionEvent.speechEnded],
/// call [finish] to get that turn's audio and reset for the next one.
class VoiceActivityDetection {
  final nobodywho.RustVoiceActivityDetection _vad;

  VoiceActivityDetection._(this._vad);

  /// Load a voice activity detector.
  ///
  /// [sampleRate] — rate of the audio you'll pass to [push]; anything other
  /// than 16kHz is resampled internally.
  /// [source] — HuggingFace repo (`hf://owner/repo`) or local dir for the
  /// Silero VAD ONNX model; omit to use the default (`hf://onnx-community/silero-vad`).
  static Future<VoiceActivityDetection> load({
    required int sampleRate,
    String? source,
    double? threshold,
    int? minSilenceDurationMs,
    int? minSpeechDurationMs,
    int? prerollDurationMs,
  }) async {
    final vad = await nobodywho.RustVoiceActivityDetection.load(
      sampleRate: sampleRate,
      source: source,
      threshold: threshold,
      minSilenceDurationMs: minSilenceDurationMs,
      minSpeechDurationMs: minSpeechDurationMs,
      prerollDurationMs: prerollDurationMs,
    );
    return VoiceActivityDetection._(vad);
  }

  /// Feed the newest chunk of audio (not the whole accumulated buffer —
  /// [VoiceActivityDetection] tracks the current turn internally). Always
  /// returns the current confirmed state: [VoiceActivityDetectionEvent.speech]/[VoiceActivityDetectionEvent.silence]
  /// if unchanged since the last call, or [VoiceActivityDetectionEvent.speechStarted]/[VoiceActivityDetectionEvent.speechEnded]
  /// on the call that confirmed the transition.
  nobodywho.VoiceActivityDetectionEvent push(List<int> chunk) => _vad.push(chunk: chunk);

  /// Return the current turn's captured audio (from the confirmed
  /// [VoiceActivityDetectionEvent.speechStarted], including a small pre-roll, through to
  /// [VoiceActivityDetectionEvent.speechEnded]) and reset internal state for the next turn.
  /// Empty if speech was never confirmed.
  Int16List finish() => _vad.finish();

  /// Detect every speech segment in a complete audio buffer, returning
  /// each segment's audio (with a short pre-roll) in order. Unlike [push],
  /// correctly finds every segment regardless of buffer size — use this
  /// for offline/batch processing instead of live streaming.
  ///
  /// ```dart
  /// for (final audio in vad.segment(fullRecording)) {
  ///   transcribe(audio);
  /// }
  /// ```
  List<Int16List> segment(List<int> samples) => _vad.segment(samples: samples);
}

/// Sampler preset factory methods.
///
/// Every preset builds on [defaultSampler] and adds its own step on top, replacing
/// the default step of the same kind if there is one. [greedy] is the exception: it
/// always picks the most probable token, so it needs no steps.
///
/// [constrainWithJsonSchema] accepts either a [Map] or a JSON string.
class SamplerPresets {
  SamplerPresets._();

  static nobodywho.SamplerConfig constrainWithJsonSchema({required dynamic schema}) {
    final String schemaStr = schema is String ? schema : jsonEncode(schema);
    return nobodywho.SamplerPresets.constrainWithJsonSchema(schema: schemaStr);
  }

  static nobodywho.SamplerConfig constrainWithRegex({required String pattern}) =>
      nobodywho.SamplerPresets.constrainWithRegex(pattern: pattern);

  static nobodywho.SamplerConfig constrainWithGrammar({required String grammar}) =>
      nobodywho.SamplerPresets.constrainWithGrammar(grammar: grammar);

  static nobodywho.SamplerConfig defaultSampler() =>
      nobodywho.SamplerPresets.defaultSampler();

  static nobodywho.SamplerConfig dry() => nobodywho.SamplerPresets.dry();

  /// Deprecated: Use [constrainWithJsonSchema] for schema-validated JSON.
  @Deprecated('Use constrainWithJsonSchema() for schema-validated JSON.')
  static nobodywho.SamplerConfig json() => nobodywho.SamplerPresets.json();

  static nobodywho.SamplerConfig greedy() => nobodywho.SamplerPresets.greedy();

  static nobodywho.SamplerConfig temperature({required double temperature}) =>
      nobodywho.SamplerPresets.temperature(temperature: temperature);

  static nobodywho.SamplerConfig topK({required int topK}) =>
      nobodywho.SamplerPresets.topK(topK: topK);

  static nobodywho.SamplerConfig topP({required double topP}) =>
      nobodywho.SamplerPresets.topP(topP: topP);
}
