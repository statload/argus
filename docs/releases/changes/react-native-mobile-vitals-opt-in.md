---
packages: [react-native]
type: fix
wire: false
commits: []
---
**Mobile vitals are off by default** (on by default since 0.5.0): their cost on a device (CPU, battery, the native
performance module's sampling) has not been measured on a real phone yet, and an SDK must not spend an app's
device budget on an unmeasured default. Turn them on with `init({ mobileVitals: true })` or a share of sessions with
`{ sampleRate }`; nothing else changes about them. `argus-build setup` writes no `mobileVitals` option, so a
setup-generated init has them off. They become a default again once the device cost is measured and published.
