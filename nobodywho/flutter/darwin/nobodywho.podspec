framework_name = "nobodywho_flutter.xcframework"
frameworks_dir = File.join(__dir__, 'Frameworks')
vendored_framework = File.join(frameworks_dir, framework_name)

# Resolve xcframework using Dart script
# This supports multiple resolution strategies:
# 1. Environment variable override (NOBODYWHO_FLUTTER_XCFRAMEWORK_PATH)
# 2. Local build in Frameworks/ (from scripts/build_darwin.sh)
# 3. Cached download
# 4. Download from GitHub releases

script_path = File.join(__dir__, '..', 'tool', 'resolve_binary.dart')
cache_dir = File.join(__dir__, '..', '.dart_tool', 'nobodywho_cache')

# Run the Dart script to resolve the xcframework path
resolve_output = `dart run "#{script_path}" --platform=darwin --build-type=release --cache-dir="#{cache_dir}" 2>&1`
resolve_status = $?.exitstatus

if resolve_status != 0
  raise "Error: Failed to resolve NobodyWho xcframework:\n#{resolve_output}\n" \
        "You can manually set NOBODYWHO_FLUTTER_XCFRAMEWORK_PATH to point to your xcframework."
end

# The script outputs the path to stdout (last line), with status messages to stderr
xcframework_path = resolve_output.strip.split("\n").last

unless File.exist?(xcframework_path)
  raise "Error: Resolved xcframework path does not exist: #{xcframework_path}"
end

# Copy the framework into the local Frameworks directory, unless it is already
# there (e.g. a locally built xcframework).
if File.expand_path(xcframework_path) != File.expand_path(vendored_framework)
  `
  mkdir -p "#{frameworks_dir}"
  cd "#{frameworks_dir}"
  if [ -d "#{framework_name}" ]
  then
    echo "Found existing framework. Removing..."
    rm -rf "#{framework_name}"
  fi
  echo "Copying framework from #{xcframework_path}..."
  # IMPORTANT: Use -R not -r. On macOS, cp -r follows/dereferences symlinks,
  # which breaks the versioned framework bundle structure required for code signing.
  cp -R "#{xcframework_path}" "./#{framework_name}"
  `
end

Pod::Spec.new do |s|
  s.name             = 'nobodywho'
  s.version          = '0.1.0'
  s.summary          = 'Flutter FFI plugin for NobodyWho - local LLM inference'
  s.description      = <<-DESC
Flutter FFI plugin for NobodyWho - local LLM inference with tool calling, embeddings, and cross-encoding
                       DESC
  s.homepage         = 'https://nobodywho.ooo'
  s.license          = { :file => '../LICENSE' }
  s.author           = { 'Your Company' => 'email@example.com' }

  s.source           = { :path => '.' }
  s.libraries = 'c++'
  s.frameworks = 'Accelerate'

  # If your plugin requires a privacy manifest, for example if it collects user
  # data, update the PrivacyInfo.xcprivacy file to describe your plugin's
  # privacy impact, and then uncomment this line. For more information,
  # see https://developer.apple.com/documentation/bundleresources/privacy_manifest_files
  # s.resource_bundles = {'nobodywho_privacy' => ['Resources/PrivacyInfo.xcprivacy']}

  s.ios.dependency 'Flutter'
  s.osx.dependency 'FlutterMacOS'

  s.ios.deployment_target = '18.5'
  s.osx.deployment_target = '11.0'

  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    'EXCLUDED_ARCHS[sdk=iphonesimulator*]' => 'i386 x86_64'
  }
  s.user_target_xcconfig = {
    'EXCLUDED_ARCHS[sdk=iphonesimulator*]' => 'i386 x86_64'
  }
  s.swift_version = '5.0'

  # this is where we include the pre-compiled nobodywho code
  s.vendored_frameworks = "Frameworks/#{framework_name}"
end
