@Timeout(Duration(seconds: 600))
// TODO ^ kind a sucks that we need this high a timeout
//      the issue is mostly that the llvmpipe stuff we're doing inside nix sandbox is slow as hell
import 'package:nobodywho/nobodywho.dart' as nobodywho;
import 'package:test/test.dart';
import 'dart:convert';
import 'dart:io';

List<List<double>> multiplyMatrices(
  List<List<double>> a,
  List<List<double>> b,
) {
  final rowsA = a.length;
  final colsA = a[0].length;
  final colsB = b[0].length;

  // Initialize result matrix with zeros
  final result = List.generate(rowsA, (_) => List.filled(colsB, 0.0));

  for (var i = 0; i < rowsA; i++) {
    for (var j = 0; j < colsB; j++) {
      for (var k = 0; k < colsA; k++) {
        result[i][j] += a[i][k] * b[k][j];
      }
    }
  }

  return result;
}

String multiplyStrings({required Map<String, int> mapOfStrings}) {
  return mapOfStrings.entries
      .map((e) => e.key * e.value)
      .reduce((acc, curr) => acc + curr);
}

String setIntersection({required Set<int> set1, required Set<int> set2}) {
  return set1.intersection(set2).toString();
}

String sparklify({required String text}) {
  print("Sparklify called!");
  return '✨$text✨';
}

// the name of this tool doesn't really make sense
// but that helps is ensure it was called
Future<String> strongify({required String text}) async {
  print("Strongify called!");
  return 'WOW $text WOW';
}

String addListOfVectors({required List<List<int>> listOfVectors}) {
  List<int> sum = listOfVectors.reduce(
    (acc, vec) => [for (int i = 0; i < acc.length; i++) acc[i] + vec[i]],
  );
  return sum.toString();
}

String noArgs() {
  print("noArgs called!");
  return "This function has no args!";
}

String mutliplySquareMatrices({
  required List<List<List<double>>> listOfMatrices,
}) {
  return listOfMatrices
      .reduce((accu, curr) => multiplyMatrices(accu, curr))
      .toString();
}

String addTwoNumbers({required double a, required double b}) {
  return (a + b).toString();
}

void main() {
  // Initialize flutter_rust_bridge once for the whole file. A top-level
  // setUpAll runs before any group, even when a CI job filters to a single
  // group with `--name`. (flutter_rust_bridge throws on double-init, so we keep
  // a single init here rather than one per group.)
  setUpAll(() async {
    await nobodywho.NobodyWho.init();
  });

  group('A group of tests', () {
    final modelPath = Platform.environment["TEST_MODEL"];
    if (modelPath == null) return; // skip all LLM tests if no model provided
    nobodywho.Chat? chat;

    Future<nobodywho.Chat> createChat() async {
      final multiplyStringsTool = nobodywho.Tool(
        function: multiplyStrings,
        name: "multiplyStrings",
        description:
            "Takes each String in the map and multiplies (concatenates it to itself) by its value.",
      );

      final setIntersectionTool = nobodywho.Tool(
        function: setIntersection,
        name: "setIntersection",
        description: "Returns the intersection between set1 and set2.",
      );

      final sparklify_tool = nobodywho.Tool(
        function: sparklify,
        name: "sparklify",
        description: "Applies the sparklify effect to a string",
        parameterDescriptions: {"text": "The text to be sparklified."},
      );

      final strongify_tool = nobodywho.Tool(
        function: strongify,
        name: "strongify",
        description: "Applies the strongify effect to a string",
      );

      final noargs_tool = nobodywho.Tool(
        function: noArgs,
        name: "noArgs",
        description: "This function does nothing and returns some string",
      );

      final addTwoNumbersTool = nobodywho.Tool(
        function: addTwoNumbers,
        name: "addTwoNumbers",
        description: "This function adds up the two numbers.",
      );

      final addListOfVectorsTool = nobodywho.Tool(
        function: addListOfVectors,
        name: "addListOfVectors",
        description: "Does vector addition on the list of vectors provided",
        parameterDescriptions: {
          "listOfVectors":
              "List of vectors to added. Each vector must of same length",
        },
      );

      final multiplySquareMatricesTool = nobodywho.Tool(
        function: mutliplySquareMatrices,
        name: "multiplySquareMatrices",
        description: "Multiplies all the matrices in list together.",
        parameterDescriptions: {
          "listOfMatrices":
              "List of matrices to multiply. Each matrix must be a square matrix and they must all be of the same dimension.",
        },
      );

      return nobodywho.Chat.fromPath(
        modelPath: modelPath,
        systemPrompt: "",
        contextSize: 2048,
        templateVariables: {"enable_thinking" : false},
        tools: [
          sparklify_tool,
          strongify_tool,
          noargs_tool,
          addTwoNumbersTool,
          addListOfVectorsTool,
          multiplySquareMatricesTool,
          multiplyStringsTool,
          setIntersectionTool,
        ],
      );
    }

    setUp(() async {
      chat = await createChat();
    });

    test('Capital of Denmark test', () async {
      final responseStream = await chat!.ask("What is the capital of Denmark?");
      String response = "";
      await for (final token in responseStream) {
        response += token;
      }
      expect(response, contains("Copenhagen"));
    });

    test('Tokenize test', () async {
      final tokens = await chat!.tokenize("Hey!");
      expect(tokens, equals([18665, 0]));
    });

    test('Stats test', () async {
      await chat!.ask("What is the capital of Denmark?").completed();
      final stats = await chat!.getStats();
      expect(stats.contextUsed, greaterThan(0));
      expect(stats.contextUsed, lessThanOrEqualTo(stats.contextSize));
    });

    test('Context shift options', () async {
      await nobodywho.Chat.fromPath(
        modelPath: modelPath,
        contextSize: 1024,
        contextShift: nobodywho.ContextShiftOptions(
          keepFirstTurns: 2,
          keepLastTurns: 3,
          target: nobodywho.ShiftTarget.tokens(256),
        ),
      );
      await nobodywho.Chat.fromPath(
        modelPath: modelPath,
        contextShift: nobodywho.ContextShiftOptions(enabled: false),
      );
      await expectLater(
        nobodywho.Chat.fromPath(
          modelPath: modelPath,
          contextSize: 1024,
          contextShift: nobodywho.ContextShiftOptions(
            target: nobodywho.ShiftTarget.tokens(1024),
          ),
        ),
        throwsA(anything),
      );
    });

    test('Set context shift', () async {
      await chat!.setContextShift(nobodywho.ContextShiftOptions(
        target: nobodywho.ShiftTarget.fraction(0.25),
      ));
      await expectLater(
        chat!.setContextShift(nobodywho.ContextShiftOptions(keepLastTurns: 0)),
        throwsA(anything),
      );
    });

    test('Tool calling test', () async {
      final responseStream = await chat!.ask(
        "Can you please sparklify the string 'Foopdoop'?",
      );
      String response = "";
      await for (final token in responseStream) {
        response += token;
      }
      expect(response, contains("✨Foopdoop✨"));
    });

    test('Async tool calling test', () async {
      final responseStream = await chat!.ask(
        "Can you please strongify the string 'Wrawr'?",
      );
      String response = "";
      await for (final token in responseStream) {
        response += token;
      }

      expect(response, contains("WOW Wrawr WOW"));
    });

    test('Complete replaces the history and ask continues it', () async {
      final messages = [
        nobodywho.userMessage("Who was the first person to walk on the moon?"),
        nobodywho.assistantMessage("Neil Armstrong."),
        nobodywho.userMessage("Which year did he do it? Answer with only the year."),
      ];

      final response = await chat!.complete(messages).completed();
      expect(response, contains("1969"));

      // The supplied messages replace the history, with the reply appended
      final history = await chat!.getChatHistory();
      expect(history.length, equals(messages.length + 1));
      expect(history.last, isA<nobodywho.Message_Assistant>());

      // ...so ask() continues that conversation
      final followUp = await chat!
          .ask("Who are we talking about? Answer with only the name.")
          .completed();
      expect(followUp, contains("Armstrong"));
    });

    test('Complete rejects a history ending in an assistant message', () async {
      await expectLater(
        chat!.complete([
          nobodywho.userMessage("Was the cat a tabby?"),
          nobodywho.assistantMessage("Aye, "),
        ]),
        throwsA(anything),
      );
    });

    test('Complete options stick', () async {
      await chat!.complete(
        [nobodywho.userMessage("Say hi.")],
        templateVariables: {"enable_thinking": true},
      ).completed();
      expect(await chat!.getTemplateVariables(), {"enable_thinking": true});

      // ...and a call without them keeps what was set
      await chat!.complete([nobodywho.userMessage("Say hi again.")]).completed();
      expect(await chat!.getTemplateVariables(), {"enable_thinking": true});
    });

    test('Tool calling with no arguments test', () async {
      await chat!
          .ask(
            "Please make a call to the noArgs function and show me the exact output!",
          )
          .completed();
      final history = await chat!.getChatHistory();
      final toolCall = history.firstWhere((m) => m is nobodywho.Message_Tool);

      expect(toolCall.content.text, contains("This function has no args!"));
    });

    test('Tool calling for doubles', () async {
      await chat!
          .ask("Please use the provided tool to add the numbers 13 and 17")
          .completed();
      final history = await chat!.getChatHistory();
      final toolCall = history.firstWhere((m) => m is nobodywho.Message_Tool);

      expect(toolCall.content.text, contains("30"));
    });

    test('Tool calling with 2 layer nested list arguments', () async {
      await chat!
          .ask(
            "Please use the provided tool to add the vectors [[1,2,3],[4,5,6],[7,8,9]].",
          )
          .completed();
      final history = await chat!.getChatHistory();
      final toolCall = history.firstWhere((m) => m is nobodywho.Message_Tool);

      expect(toolCall.content.text, contains("[12, 15, 18]"));
    });

    test('Tool calling with 3 layer nested list arguments', () async {
      await chat!
          .ask(
            "Please use the provided tool multiply the three 2x2 matrices [[1, 2],[3, 5]], [[1, 3],[13, 4]] and [[-5, 2],[23, 3]].",
          )
          .completed();
      final history = await chat!.getChatHistory();
      final toolCall = history.firstWhere((m) => m is nobodywho.Message_Tool);

      expect(toolCall.content.text, contains("[[118.0, 87.0], [327.0, 223.0]]"));
    });

    test('Tool calling for maps', () async {
      await chat!
          .ask(
            "Please use the provided tool to multiply the strings Hello and BingBong by 2 and 3 respectively.",
          )
          .completed();
      final history = await chat!.getChatHistory();
      final toolCall = history.firstWhere((m) => m is nobodywho.Message_Tool);

      expect(toolCall.content.text, contains("BingBongBingBongBingBong"));
    });

    test('Tool calling for sets', () async {
      await chat!
          .ask(
            "Please use the provided tool to find the intersection between the sets {12,4,6,7,8} and {12,5,7,3,4}.",
          )
          .completed();
      final history = await chat!.getChatHistory();
      final toolCall = history.firstWhere((m) => m is nobodywho.Message_Tool);

      expect(toolCall.content.text, contains("{12, 4, 7}"));
    });

    test('Get chat history', () async {
      await chat!.ask("Hello!").completed();
      final messages = await chat!.getChatHistory();
      print(messages);
      expect(messages.length, equals(2));
      // TODO: test content of messages
    });

    test('Tool call message has correct structure in chat history', () async {
      // Trigger a tool call
      await chat!.ask("Please sparklify the word 'test'").completed();

      final messages = await chat!.getChatHistory();

      // Find the tool calls message (assistant requesting tool call)
      final toolCallsMessage =
          messages.firstWhere(
                (m) => m is nobodywho.Message_Assistant && m.toolCalls != null,
                orElse: () =>
                    throw Exception('No tool calls message found in history'),
              )
              as nobodywho.Message_Assistant;

      // Check there's at least one tool call
      expect(toolCallsMessage.toolCalls!, isNotEmpty);

      // Get the first tool call and verify its properties
      final toolCall = toolCallsMessage.toolCalls!.first;
      expect(toolCall.name, equals('sparklify'));

      // The arguments should contain the text parameter
      expect(toolCall.arguments, isNotNull);
      expect(toolCall.arguments, isA<Map<String, dynamic>>());
      final args = toolCall.arguments as Map<String, dynamic>;
      expect(args.containsKey('text'), isTrue);
      expect(args['text'], equals('test'));

      // Find the tool response message
      final toolRespMessage =
          messages.firstWhere(
                (m) => m is nobodywho.Message_Tool,
                orElse: () => throw Exception(
                  'No tool response message found in history',
                ),
              )
              as nobodywho.Message_Tool;

      // Check the tool response
      expect(toolRespMessage.name, equals('sparklify'));
      expect(toolRespMessage.content.text, contains('✨test✨'));
      expect(toolCall.id, isNotNull);
      expect(toolRespMessage.toolCallId, equals(toolCall.id));
    });

    test('Tools work with custom sampler', () async {
      final sampler = nobodywho.SamplerBuilder()
          .topP(topP: 0.9, minKeep: 20)
          .temperature(temperature: 1.2)
          .dist();
      await chat!.setSamplerConfig(sampler);
      final response = await chat!
          .ask("Can you please strongify the string 'Wrawr'?")
          .completed();

      expect(response, contains("WOW Wrawr WOW"));
    });

    test('Tools work with sampler presets', () async {
      final sampler = nobodywho.SamplerPresets.temperature(temperature: 1.2);
      await chat!.setSamplerConfig(sampler);
      final response = await chat!
          .ask("Can you please strongify the string 'Wrawr'?")
          .completed();

      expect(response, contains("WOW Wrawr WOW"));
    });

    test('Sampler actually affects output', () async {
      // Test that greedy sampler gives deterministic output
      await chat!.setSamplerConfig(nobodywho.SamplerPresets.greedy());

      final response1 = await chat!.ask("Say exactly: 'Hello'").completed();
      // Use a fresh context so both runs evaluate the full prompt, rather
      // than comparing batched prefill with a cached-prefix token replay.
      final secondChat = await createChat();
      await secondChat.setSamplerConfig(nobodywho.SamplerPresets.greedy());
      final response2 = await secondChat.ask("Say exactly: 'Hello'").completed();

      expect(response1, equals(response2)); // Should be identical with greedy
    });

    test('SamplerBuilder constraints run before truncation steps', () async {
      // topK(1) first on purpose: the constraint has to be moved ahead of it,
      // or the single surviving candidate is unlikely to be grammar-valid and
      // generation aborts. The literal is one no model would answer with on
      // its own, so passing proves the constraint applied.
      final sampler = nobodywho.SamplerBuilder()
          .topK(topK: 1)
          .constrainWithRegex(pattern: "zqxjvkw")
          .dist();
      await chat!.setSamplerConfig(sampler);
      final response = await chat!
          .ask("Explain in detail why the sky appears blue.")
          .completed();
      expect(response, equals("zqxjvkw"));
    });

    test('SamplerBuilder combines a JSON schema with a temperature', () async {
      final sampler = nobodywho.SamplerBuilder()
          .constrainWithJsonSchema(
            schema:
                '{"type":"object","properties":{"name":{"type":"string"}},'
                '"required":["name"],"additionalProperties":false}',
          )
          .temperature(temperature: 0.8)
          .dist();
      await chat!.setSamplerConfig(sampler);
      final response = await chat!
          .ask("Give me a person as JSON with a name field.")
          .completed();

      final parsed = jsonDecode(response) as Map<String, dynamic>;
      expect(parsed.containsKey('name'), isTrue);
    });

    test('constrain_with_grammar enforces Lark grammar', () async {
      final sampler = nobodywho.SamplerPresets.constrainWithGrammar(
        grammar: 'start: "yes" | "no"',
      );
      await chat!.setSamplerConfig(sampler);
      final response = await chat!
          .ask("Explain in detail why the sky appears blue.")
          .completed();
      expect(response, anyOf(equals("yes"), equals("no")));
    });

    test('constrain_with_grammar also accepts GBNF input', () async {
      final sampler = nobodywho.SamplerPresets.constrainWithGrammar(
        grammar: 'root ::= "yes" | "no"',
      );
      await chat!.setSamplerConfig(sampler);
      final response = await chat!
          .ask("Explain in detail why the sky appears blue.")
          .completed();
      expect(response, anyOf(equals("yes"), equals("no")));
    });

    test('Cosine similarity works', () {
      // Test with simple vectors
      final vec1 = [1.0, 2.0, 3.0];
      final vec2 = [4.0, 5.0, 6.0];

      final similarity = nobodywho.cosineSimilarity(a: vec1, b: vec2);

      // Check return type
      expect(similarity, isA<double>());

      // Cosine similarity should be between -1 and 1
      expect(similarity, greaterThanOrEqualTo(-1.0));
      expect(similarity, lessThanOrEqualTo(1.0));

      // Test self-similarity (should be 1.0)
      final selfSim = nobodywho.cosineSimilarity(a: vec1, b: vec1);
      expect(selfSim, closeTo(1.0, 0.001));

      // Test orthogonal vectors (should be close to 0)
      final orthogonal1 = [1.0, 0.0, 0.0];
      final orthogonal2 = [0.0, 1.0, 0.0];
      final orthogonalSim = nobodywho.cosineSimilarity(
        a: orthogonal1,
        b: orthogonal2,
      );
      expect(orthogonalSim, closeTo(0.0, 0.001));

      // Test opposite vectors (should be close to -1)
      final opposite1 = [1.0, 2.0, 3.0];
      final opposite2 = [-1.0, -2.0, -3.0];
      final oppositeSim = nobodywho.cosineSimilarity(
        a: opposite1,
        b: opposite2,
      );
      expect(oppositeSim, closeTo(-1.0, 0.001));
    });

    test('set_tools changes available tools', () async {
      // Create a chat with only sparklify tool
      final sparklify_tool = nobodywho.Tool(
        function: sparklify,
        name: "sparklify",
        description: "Applies the sparklify effect to a string",
      );

      final testChat = await nobodywho.Chat.fromPath(
        modelPath: modelPath,
        systemPrompt: "",
        contextSize: 1024,
        templateVariables: {"enable_thinking" : false},
        tools: [sparklify_tool],
      );

      // Verify sparklify tool works
      final response1 = await testChat
          .ask("Please sparklify the word 'hello'")
          .completed();
      expect(response1, contains("✨hello✨"));

      // Change tools to strongify
      final strongify_tool = nobodywho.Tool(
        function: strongify,
        name: "strongify",
        description: "Applies the strongify effect to a string",
      );

      await testChat.setTools([strongify_tool]);

      // Reset history but keep new tools
      await testChat.resetHistory();

      // Verify strongify tool now works
      final response2 = await testChat
          .ask("Please strongify the word 'test'")
          .completed();
      expect(response2, contains("WOW test WOW"));
    });

    test('Python tool hello world', () async {
      final pythonChat = await nobodywho.Chat.fromPath(
        modelPath: modelPath,
        allowThinking: false,
        tools: [nobodywho.Tool.python()],
      );

      await pythonChat
          .ask(
            'Write a hello world script in python and run it with the python tool.'
          )
          .completed();

      final history = await pythonChat.getChatHistory();
      final toolCalls = history
          .whereType<nobodywho.Message_Assistant>()
          .where((m) => m.toolCalls != null)
          .expand((m) => m.toolCalls!)
          .toList();
      final toolResponses = history
          .whereType<nobodywho.Message_Tool>()
          .toList();
      expect(toolCalls.length, greaterThanOrEqualTo(1));
      expect(toolCalls[0].name, equals('run_python'));
      expect(toolResponses.length, greaterThanOrEqualTo(1));
      expect(
        toolResponses[0].content.text.toLowerCase(),
        allOf(contains('hello'), contains("world")),
      );
    });

    test('Encoder.fromPath creates encoder and encodes text', () async {
      final modelPath = Platform.environment["TEST_EMBEDDINGS_MODEL"];
      if (modelPath == null) {
        return; // Skip test if model not provided
      }

      final encoder = await nobodywho.Encoder.fromPath(modelPath: modelPath);
      final embeddings = await encoder.encode(text: "Test text for embedding.");
      final batched = await encoder.encodeBatch(
        texts: ["Test text for embedding.", "Another text."],
      );

      // Basic checks
      expect(embeddings, isA<List<double>>());
      expect(embeddings.length, greaterThan(0));
      expect(embeddings, isNotEmpty);
      expect(batched.length, 2);
      expect(batched.every((embedding) => embedding.length == embeddings.length), isTrue);
      for (var i = 0; i < embeddings.length; i++) {
        expect(batched.first[i], closeTo(embeddings[i], 1e-5));
      }

      // Verify self-similarity is close to 1.0 (embeddings make sense)
      final selfSim = nobodywho.cosineSimilarity(a: embeddings, b: embeddings);
      expect(selfSim, closeTo(1.0, 0.001));
    });

    test(
      'CrossEncoder.fromPath creates cross encoder and ranks documents',
      () async {
        final modelPath = Platform.environment["TEST_CROSSENCODER_MODEL"];
        if (modelPath == null) {
          return; // Skip test if model not provided
        }

        final crossEncoder = await nobodywho.CrossEncoder.fromPath(
          modelPath: modelPath,
        );
        final documents = [
          "Paris is the capital of France.",
          "Berlin is the capital of Germany.",
          "The weather is nice today.",
        ];

        final scores = await crossEncoder.rank(
          query: "What is the capital of France?",
          documents: documents,
        );

        // Basic checks
        expect(scores, isA<List<double>>());
        expect(scores.length, equals(documents.length));
        expect(scores, isNotEmpty);

        // Verify most relevant document has highest score
        expect(scores[0], greaterThan(scores[1]));
        expect(scores[0], greaterThan(scores[2]));
      },
    );
  });

  group('Message struct tests', () {
    test('Message.user constructor creates correct instance', () {
      final msg = nobodywho.userMessage('Hello, world!');

      expect(msg, isA<nobodywho.Message_User>());
      expect((msg as nobodywho.Message_User).content, equals(nobodywho.textContent('Hello, world!')));
    });

    test('Message constructors for different roles', () {
      final userMsg = nobodywho.userMessage('User message');
      final assistantMsg = nobodywho.assistantMessage('Assistant message');
      final systemMsg = nobodywho.systemMessage('System message');

      expect(userMsg, isA<nobodywho.Message_User>());
      expect(assistantMsg, isA<nobodywho.Message_Assistant>());
      expect(systemMsg, isA<nobodywho.Message_System>());
    });

    test('Message.assistant with empty content', () {
      final msg = nobodywho.assistantMessage('');

      expect((msg as nobodywho.Message_Assistant).content, equals(nobodywho.textContent('')));
    });

    test('Message.user with multiline content', () {
      final content = 'Line 1\nLine 2\nLine 3';
      final msg = nobodywho.userMessage(content);

      expect((msg as nobodywho.Message_User).content, equals(nobodywho.textContent(content)));
    });

    test('Message.user with special characters', () {
      final content = 'Hello! 🎉 Special chars: <>&"\'';
      final msg = nobodywho.userMessage(content);

      expect((msg as nobodywho.Message_User).content, equals(nobodywho.textContent(content)));
    });

    test('Message.tool constructor creates correct instance', () {
      final msg = nobodywho.toolMessage('calculator', '42');

      expect(msg, isA<nobodywho.Message_Tool>());
      expect((msg as nobodywho.Message_Tool).name, equals('calculator'));
      expect(msg.content, equals(nobodywho.textContent('42')));
      expect(msg.toolCallId, isNull);
    });

    test('Message.tool keeps the id of the call it answers', () {
      final msg = nobodywho.toolMessage('calculator', '42', toolCallId: 'call_1');

      expect((msg as nobodywho.Message_Tool).toolCallId, equals('call_1'));
    });

    test('Message.tool with JSON content', () {
      final jsonContent = '{"result": 42, "status": "success"}';
      final msg = nobodywho.toolMessage('api_call', jsonContent);

      expect((msg as nobodywho.Message_Tool).content, equals(nobodywho.textContent(jsonContent)));
    });

    test('Message variants are distinguishable', () {
      final textMsg = nobodywho.userMessage('Hello');
      final toolRespMsg = nobodywho.toolMessage('test_tool', 'result');

      expect(textMsg, isA<nobodywho.Message_User>());
      expect(textMsg, isNot(isA<nobodywho.Message_Tool>()));
      expect(toolRespMsg, isA<nobodywho.Message_Tool>());
      expect(toolRespMsg, isNot(isA<nobodywho.Message_User>()));
    });

    test('Message equality works correctly', () {
      final msg1 = nobodywho.userMessage('Hello');
      final msg2 = nobodywho.userMessage('Hello');
      final msg3 = nobodywho.userMessage('Different');

      expect(msg1, equals(msg2));
      expect(msg1, isNot(equals(msg3)));
    });

    test('Message hashCode is consistent', () {
      final msg1 = nobodywho.userMessage('Hello');
      final msg2 = nobodywho.userMessage('Hello');

      expect(msg1.hashCode, equals(msg2.hashCode));
    });

    test('Message can be used in collections', () {
      final messages = <nobodywho.Message>[
        nobodywho.systemMessage('You are helpful'),
        nobodywho.userMessage('Hi'),
        nobodywho.assistantMessage('Hello!'),
      ];

      expect(messages.length, equals(3));
      expect(messages[0], isA<nobodywho.Message_System>());
      expect(messages[1], isA<nobodywho.Message_User>());
    });

    test('Message copyWith works for Message_User', () {
      final original =
          nobodywho.userMessage('Original')
              as nobodywho.Message_User;

      final modified = original.copyWith(content: nobodywho.textContent('Modified'));

      expect(modified, isA<nobodywho.Message_User>());
      expect(modified.content, equals(nobodywho.textContent('Modified')));
      expect(original.content, equals(nobodywho.textContent('Original'))); // Original unchanged
    });

    test('Message copyWith works for Message_Tool', () {
      final original =
          nobodywho.toolMessage('original_tool', 'result')
              as nobodywho.Message_Tool;

      final modified = original.copyWith(name: 'new_tool');

      expect(modified, isA<nobodywho.Message_Tool>());
      expect(modified.name, equals('new_tool'));
      expect(modified.content, equals(nobodywho.textContent('result')));
      expect(original.name, equals('original_tool')); // Original unchanged
    });
  });

  // ---------------------------------------------------------------------------
  // SpeechToText (Whisper)
  // ---------------------------------------------------------------------------
  group('SpeechToText', () {
    final whisperModel = Platform.environment['TEST_WHISPER_MODEL'];
    final audioFile = Platform.environment['TEST_AUDIO_FILE'];

    test('transcribes audio file', () async {
      if (whisperModel == null || audioFile == null) {
        return; // Skip test if model or audio file not provided
      }
      // Use fp32 ("default"): the q4 whisper-base encoder mis-transcribes
      // "Billy" as "Bailey", while fp32 gets it right.
      final stt = await nobodywho.SpeechToText.load(source: whisperModel, quantization: 'default');
      final stream = stt.transcribeFile(audioFile);
      final text = await stream.completed();
      expect(text.toLowerCase(), contains('ron'));
      expect(text.toLowerCase(), contains('billy'));
    });
  });
}
