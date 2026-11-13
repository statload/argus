require 'json'

package = JSON.parse(File.read(File.join(__dir__, 'package.json')))

# Exact pin. The Swift code in ios/KSCrashCollector.swift was written and type-checked against the
# headers of this tag; KSCrash's user-info / report-store API differs between minor releases.
# Bump only together with a re-read of those headers and the README "Pinned versions" table.
KSCRASH_VERSION = '2.6.1'

Pod::Spec.new do |s|
  s.name           = 'ArgusObservability'
  s.version        = package['version']
  s.summary        = package['description']
  s.description    = package['description']
  s.license        = package['license']
  s.author         = package['author']
  s.homepage       = package['homepage']
  s.platforms      = { :ios => '16.4' }
  s.swift_version  = '5.9'
  s.source         = { :git => package['repository']['url'], :tag => "v#{s.version}" }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'
  # Recording only: no Installations / Sinks / Filters (we deliver reports ourselves), no
  # Profiler, no Monitors (MetricKit), no BootTime / DiscSpace monitors.
  s.dependency 'KSCrash/Recording', KSCRASH_VERSION

  s.source_files = 'ios/**/*.swift'
  s.exclude_files = 'ios/Tests/**/*'

  # The Rust mobile core (docs/adr/0009-mobile-rust-core.md) is opt-in. Only an app that asked for
  # it — `rustCore: true` in the config plugin, which writes `argus.rustCore` into
  # Podfile.properties.json — links the prebuilt static library. Everybody else adds zero bytes:
  # the Swift code that calls the core is behind `#if canImport(ArgusCoreFFI)`.
  # Checked with File.exist?, not read-and-rescue: CocoaPods 1.16.2 reports an exception raised
  # while a podspec is evaluated even when the podspec rescues it (seen with `pod ipc spec` where
  # the file is absent, e.g. a project without expo prebuild).
  podfile_properties_file = File.join(Pod::Config.instance.installation_root.to_s, 'Podfile.properties.json')
  podfile_properties = File.exist?(podfile_properties_file) ? JSON.parse(File.read(podfile_properties_file)) : {}
  if ENV['ARGUS_RUST_CORE'] == '1' || podfile_properties['argus.rustCore'] == 'true'
    core = 'native-core/ios/ArgusCore.xcframework'
    unless File.exist?(File.join(__dir__, core, 'Info.plist'))
      raise "[@getargus/expo] rustCore is enabled but #{core} is missing from the package " \
            '(a source checkout: run scripts/mobile-core-build.sh ios).'
    end
    s.vendored_frameworks = core
  end
  s.resource_bundles = { 'ArgusObservability_privacy' => ['ios/PrivacyInfo.xcprivacy'] }

  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    'SWIFT_COMPILATION_MODE' => 'wholemodule'
  }

  s.test_spec 'Tests' do |test_spec|
    test_spec.source_files = 'ios/Tests/**/*.swift'
    # The tests are written against the SwiftPM harness module name; under CocoaPods the code under
    # test is the pod module itself.
    test_spec.pod_target_xcconfig = { 'OTHER_SWIFT_FLAGS' => '$(inherited) -module-alias ArgusObservabilityCore=ArgusObservability' }
  end
end
