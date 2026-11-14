| scenario | group | result | detail |
|---|---|---|---|
| doctor_healthy | diagnosis | passed |  |
| local_handled | local | passed | App.tsx:105 runScenario |
| local_unhandled | local | passed | App.tsx:94 setTimeout$argument_0 |
| local_rejection | local | passed | App.tsx:98 runScenario |
| local_render | local | passed | App.tsx:35 Bomb |
| local_native | local | passed | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| local_before_init | local | passed |  |
| local_consent_withheld | local | passed |  |
| net_server_down | network | passed |  |
| net_dns | network | passed |  |
| net_airplane | network | passed |  |
| net_timeout | network | passed |  |
| net_reset | network | passed |  |
| net_502_html | network | passed |  |
| net_slow_killed | network | passed |  |
| net_offline_long | network | passed | fullstack.ts:181 |
| trpc_validation | trpc | passed | profile.update→TRPCError: [
  {
    "origin": "string",
    "code": "too_small",
    "minimum": 40,
    "inclusive": true,
    "path": [
      "password"
    ],
    "message":… [proven] |
| trpc_auth | trpc | passed | account.me→TRPCError: session expired [proven] |
| trpc_business | trpc | passed | order.place→TRPCError: order of 5 rejected for [email] [proven] |
| trpc_unexpected | trpc | passed | report.build→TRPCError: Cannot read properties of undefined (reading 'revenue') [proven] |
| trpc_batch | trpc | passed | order.place→TRPCError: order of 5 rejected for [email] [proven], report.build→TRPCError: Cannot read properties of undefined (reading 'revenue') [proven], db.timeout→postgresql SELECT [proven], profile.update→TRPCError: [
  {
    "origin": "string",
    "code": "invalid_format",
    "format": "email",
    "pattern": "/^(?:[A-Za-z0-9_'+\\-]+\\.)*[A-Za-z0-9_'+\\-]*[A-Z… [proven] |
| trpc_retry | trpc | passed |  |
| trpc_abort | trpc | passed |  |
| dep_pg_timeout | dependency | passed | db.timeout→postgresql SELECT [proven] |
| dep_pg_unique | dependency | passed | db.unique→postgresql INSERT fs_accounts [proven] |
| dep_pg_lost | dependency | passed | db.lost→postgresql SELECT [proven] |
| dep_redis_wrongtype | dependency | passed | cache.wrongtype→redis LPUSH [proven] |
| dep_redis_outage | dependency | passed | cache.read→redis GET [proven] |
| dep_http | dependency | passed | partner.quote→GET /quote/:id → 503 [proven] |
| dep_http_reset | dependency | failed | partner.quote: backend error has no http call on its causal path ("same_trace_only") |
| job_retry_ok | bullmq | passed | 5/5 job events in the tap's trace 728741d9 |
| job_exhaust | bullmq | passed | 6/8 job events in the tap's trace ceb5c1c3 |
| job_stall | bullmq | passed | 2/11 job events in the tap's trace e0d9afe5 |
| job_killed | bullmq | passed | 1/3 job events in the tap's trace 593c5411 |
| job_monitor_missed | bullmq | passed | ok→missed→ok |
| argus_down | argus | passed |  |
| privacy | privacy | failed | personal data in Argus: database: password in error_events, events, events_p20261109, database: token in error_events, events, events_p20261109, api: password, api: token, mcp: password, mcp: token |
| doctor_broken_key | diagnosis | passed |  |
| doctor_ingest_down | diagnosis | passed |  |
| grouping | grouping | failed | android #12 "TRPCClientError: [" holds report.build, account.me, profile.update, db.timeout, order.place, db.lost, db.unique, cache.wrongtype, cache.read, partner.quote; android #8 "TRPCClientError: fetch failed: java.io.IOException: unexpect" holds net.dns, net.server_down, net.airplane, net.timeout; android #10 "TRPCClientError: JSON Parse error: Unexpected end of input" holds net.reset, net.htm |

passed: 37, failed: 3
