Pod::Spec.new do |s|
  s.name           = 'CrashLab'
  s.version        = '1.0.0'
  s.summary        = 'Test-only crash triggers for the Argus example app'
  s.description    = 'Test-only crash triggers for the Argus example app'
  s.license        = 'UNLICENSED'
  s.author         = 'Argus'
  s.homepage       = 'https://github.com/Saati-Ne-Kadar/argus'
  s.platforms      = { :ios => '16.4' }
  s.swift_version  = '5.9'
  s.source         = { :git => '' }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'

  s.source_files = '**/*.swift'
  s.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
end
