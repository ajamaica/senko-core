# DeckCraft source mapping and verification

Baseline: DeckCraft 0.20.0 at
`99f845c691382f9d6e38d224cd19b617ac49096d`, 331 engine commands,
33 frontend commands and nine interaction/host families.

The native integration provides 254 224 typed forms for  upstream operations plus
platform text/cell editors, pickers, clipboard, views, master/layout navigation,
canvas tools, media playback, presenter, printing, preferences and assistant
services. The implementation uses the complete shared document model. It does
not expose a command console or JSON editing interface.

`upstream-features.json` retains the certification statuses of each baseline row.
The `implementation` mapping records the native source surfaces; it is distinct
from exhaustive runtime verification. Do not change a row to `verified` merely
because its command exists or an app compiles. `check_deckcraft_parity.py
--require-complete` remains strict until all row evidence and interactive auditing
are complete.

Current evidence includes 28 workflow tests, seven bridge tests, an expanded C
ABI harness, JVM geometry tests, combined native library builds, both full app
builds, production-model iPhone/iPad/Android worker proofs and independent PPTX/PDF validation. The branch incorporates main's current
shared-core changes, passes the full workspace suite and combined license checks,
and preserves the existing Sheets size budget with DeckCraft linked in.
See `docs/plans/2026-10-12-deckcraft-presentations.md` for device evidence and
remaining certification limits. QA probes live in `scripts/probes/deckcraft/`;
Android probe activities are debug-only. No omission is approved.

Budgets include 128 MiB encoded files, 256 MiB archive inflation, 2000 slides,
100 masters, 100,000 objects and a 4096-pixel preview side. They preserve the model
within mobile resource limits, rather than promising unlimited desktop capacity.
Linked media uses explicit native relinking. Physical hinge/display/audio-route
verification and exhaustive native variants remain separate from implementation
coverage.
