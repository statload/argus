---
packages: [react-native]
type: feature
wire: false
commits: [c3e6126]
---
New `init({ mmkv })` option: keeps the durable offline queue in a `react-native-mmkv` instance (use a dedicated one, e.g. `new MMKV({ id: 'argus-spool' })`) for apps that do not ship `expo-sqlite`. It wins over `sqlite`; `expo-sqlite` is then never opened. The instance is typed structurally, so the SDK adds no dependency. Order, cap, TTL and drop priority are the same as the SQLite queue; batch writes are not atomic and durability is MMKV's. Tested against a fake MMKV only.
