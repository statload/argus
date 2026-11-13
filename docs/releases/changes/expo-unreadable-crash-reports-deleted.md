---
packages: [expo]
type: fix
wire: false
commits: []
---
iOS: a stored KSCrash report that can no longer be read (overwritten, torn, not JSON) is deleted at the next drain and
counted (`counters.unreadable_report_deleted` in `getCaptureHealth()`). It used to stay in the store forever: counted
in `pending_report_count`, taking one of the `maxCrashReports` slots, and never sent. (Android already quarantined an
unreadable uncaught record; the OS exit record of that crash then becomes the crash, without a stack.)
