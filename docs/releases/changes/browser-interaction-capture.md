---
packages: [core, browser]
type: feature
wire: true
commits: []
---
User interactions in the flight recorder, for reproductions (ADR 0040, wire-v1 §9.1). `@getargus/browser` records
clicks (and taps), form submits, committed field changes and named keys (Enter, Escape, Tab, arrows) as
`domain` events `ui.click` / `ui.submit` / `ui.input` / `ui.key` in the new recorder class `interaction`
(30 entries / 16 KiB): held in memory and sent only when something fails — with an error, or with a request
that got no answer or a 5xx (sent once, ahead of that request; the request carries no `recorder` account). Each carries a value-free
`target` — `tag`, `role`, `name` (only wording the app's own code wrote: `data-argus-name`, `aria-label`, a field's
`<label>`, the text of a button / tab / menu item / checkbox / radio / switch; never link, cell or other page text,
nothing with a run of three digits), `test_id`, `href` (route shape of a same-origin link) and a short `selector`.
A field change carries `input.kind` (the input type) and `input.length` (`empty`, `1-8`, `9-32`, `33-256`, `257+`),
never the value; a password or file input only its kind. Nothing inside `[data-argus-ignore]` and no scripted
(untrusted) event is recorded. Off with `init({ collect: { interactions: false } })`; installed only while the
client is active (not when disabled or consent is withheld). `testIdAttribute` (default `data-testid`) names the
app's test id attribute. `@getargus/core`: `ArgusClient.interaction(name, attrs)` and the recorder class
`interaction` (`recorder.classes.interaction` sets its budget, `maxEntries: 0` turns it off).
