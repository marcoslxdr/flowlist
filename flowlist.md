# Flowlist — pending list

The short, user-facing list of work still outstanding. Engineering detail
(scope, evidence and history for each item) lives in
[`docs/backlog.md`](docs/backlog.md); when an item lands here, it lands
there first and this file follows. Updated 2026-12-11.

## Product

- [ ] **Project sections / real headings** — non-actionable, ordered headings
      inside a project, surviving reorder, import/export and undo.
- [ ] **Archive and resolved-item cleanup** — compacted archive storage, a
      cleanup policy for completed rows, and warnings before deleting
      containers that hide completed children.
- [ ] **Capture integrations (remaining)** — Mail Drop, Mac clippings and the
      Mac share surface. Outline paste and `.eml` import already shipped; the
      share extension still needs Developer ID signing.
- [~] **Rich notes on Android** — the Mac editor shipped; the phone still
      renders the Markdown source as plain text.

## Android parity

- [ ] Stalled and On Hold projects: dimming, completion lockout and the
      Completed reveal.
- [ ] Sequential blocking in the main task list (today only the editor dims
      blocked rows and the tick is refused with a snackbar).
- [ ] Hide step-mode chips/controls for Single-action projects.
- [ ] Focus mode on the phone (scope perspectives and search, with the
      clear-focus banner).
- [ ] Calendar events in Forecast.
- [ ] Project rows inside saved views.
- [ ] Saved-view Simple / Comprehensive editor tabs.
- [ ] Per-item notifications (the Mac's per-type rules on the phone).
- [ ] Separate light and dark custom backgrounds.
- [ ] JSON/TaskPaper import and TaskPaper export on the phone.
- [?] Play Store path — the full-screen reminder permissions need a
      justification if the phone app is ever listed; sideloading is unaffected.

## Windows / platform

- [ ] Nearby map tiles and place search off macOS (schematic fallback today).
- [ ] Calendar source off macOS (shared ICS source planned).
- [ ] Mobile-server login item on Windows (the app's own sign-in startup
      already exists; the server does not).
