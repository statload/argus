| situation | app@1.1.0 health | app@1.0.0 health | fix verification | held back by | reasons (new release) |
|---|---|---|---|---|---|
| healthy | healthy | healthy | verified | None | [] |
| regression | regressed | healthy | recurred | None | ['signal_regressions', 'fixed_issue_recurred'] |
| outage | incident | incident | verified | None | ['not_release_specific'] |
| low_traffic | low_traffic | healthy | awaiting_traffic | None | ['too_little_traffic'] |
| ingest_loss | telemetry_loss | telemetry_loss | awaiting_traffic | telemetry_loss | ['verdicts_withheld_for_lost_telemetry', 'telemetry_lost'] |
| sdk_loss | telemetry_loss | healthy | awaiting_traffic | telemetry_loss | ['verdicts_withheld_for_lost_telemetry', 'telemetry_lost'] |

all situations named correctly; none of the look-alikes is called a regression
