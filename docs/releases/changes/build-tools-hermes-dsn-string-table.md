---
packages: [build-tools]
type: fix
wire: false
commits: []
---
`argus-build verify --release … --platform ios|android`: the "DSN in the build" check reads a Hermes bytecode bundle
(`index.android.bundle`, `main.jsbundle`) through its string table instead of its raw bytes. Hermes stores its strings
back to back and packs a string that starts with the end of another into the same bytes, so the DSN
`…@argus-in.example.com` followed by `com.android.voicemail.permission.WRITE` read as
`…@argus-in.example.com.android.voicemail.permission.WRITE`, and 0.8.0 reported a correct build as carrying another
DSN (the first real Android store build, Expo SDK 57 / React Native 0.86, Hermes bytecode 98). The table is read for
bytecode versions 96 and 98 (the function header size is found, not assumed); a bundle whose table cannot be read is
searched as before, and then the expected DSN at the start of a longer run counts as found, with a note saying so.
A plain JS bundle ends a DSN at the end of its host (labels, optional port), and a host the expected one is only a
prefix of is another host.
