---
packages: [browser, core]
type: feature
wire: true
commits: []
---
Every event of the browser SDK now carries reproduction context on `device` (wire-v1 §3): the language tag
(`navigator.language`), the IANA time zone (`Intl`), the browser family and its **major** version (from
`navigator.userAgentData` where Chromium offers it, else the user agent; never the whole user agent string) and the
effective connection type when the SDK started (`navigator.connection`, where the browser has it). The reproduction
recipe shows them as `captured` instead of `not captured` (G14, ADR 0036). What the app passes in `device` wins;
`collect: { deviceContext: false }` turns it off. Values outside each field's short grammar are dropped by the
server. `DeviceInfo` (core) gains the five optional fields. Mobile connectivity is not part of this change.
