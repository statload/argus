// Preload (`node -r`) for process.test.ts: simulates a process starved of CPU right after the
// application scheduled its work. The tick runs once the main script has finished, so every
// timer the scenario set is already overdue when the event loop reaches its first timers phase.
'use strict';
process.nextTick(() => {
  const end = Date.now() + 400;
  while (Date.now() < end);
});
