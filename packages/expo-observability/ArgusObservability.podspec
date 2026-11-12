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
