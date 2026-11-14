//! SDK drop reasons and what they mean (docs/adr/0029 for the classes, docs/adr/0030 for
//! which of them can make a run look abandoned or a rate's denominator short). Pure rules.

/// The class of an SDK drop reason (`HealthSnapshot.dropped`, wire-v1 §7 and §9). The list is
/// every reason an SDK of this repository can emit (sdk-core, sdk-node, sdk-react-native, the
/// mobile core; `every_reason_an_sdk_emits_has_a_class` in the server's coverage model reads
/// them from the sources) and every reject reason of this server. A reason nobody listed here
/// is `sdk_other_drops`: counted as loss, never as "nothing happened".
pub fn drop_class(reason: &str) -> &'static str {
    match reason {
        "sampled_out" => "sdk_sampled_out",
        "rejected:quota_exceeded" | "rejected:sampled" | "rejected:subject_deleted" => "sdk_rejected_by_server",
        "rejected:duplicate_in_batch" | "throttled" => "sdk_repeats_suppressed",
        "before_send" => "sdk_before_send",
        "consent" => "sdk_consent_withheld",
        r if r.starts_with("overflow") || matches!(r, "ttl_expired" | "spool_error" | "spool_corrupt" | "queue_full" | "emergency_corrupt") => {
            "sdk_spool_eviction"
        }
        r if matches!(r, "too_large" | "bad_request" | "native_report_invalid")
            || r.starts_with("native_report_dropped:")
            || matches!(r, "rejected:invalid_schema" | "rejected:too_large" | "rejected:unsupported_kind" | "rejected:too_old" | "rejected:unknown") =>
        {
            "sdk_invalid_dropped"
        }
        _ => "sdk_other_drops",
    }
}

/// Whether events dropped for this reason can be single events of a session — a run's result
/// without its start, part of a rate's denominator — and so bias what is counted
/// (docs/adr/0030). Sampling (SDK or server) and withheld consent drop a session's telemetry
/// whole; suppressed repeats are copies of an error already reported. Everything else,
/// unknown reasons included, is loss.
pub fn biases_counts(reason: &str) -> bool {
    !matches!(drop_class(reason), "sdk_sampled_out" | "sdk_consent_withheld" | "sdk_repeats_suppressed") && reason != "rejected:sampled"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_session_drops_do_not_bias_counts_and_unknown_reasons_do() {
        for r in ["sampled_out", "consent", "throttled", "rejected:duplicate_in_batch", "rejected:sampled"] {
            assert!(!biases_counts(r), "{r}");
        }
        for r in ["overflow_low", "ttl_expired", "rejected:quota_exceeded", "before_send", "too_large", "something_new"] {
            assert!(biases_counts(r), "{r}");
        }
    }
}
