# vmd format and navigation plan

Keep the terminal workflow simple. Open a file, read it immediately, search or copy what matters, then quit or move to the next document. Ship in the order below. Each checkbox is an independently testable change. Optional items can wait until the core reading experience works well.

## Startup check after every change

**Run this check after every feature and every UX change, including individual shortcuts, visual changes and shared renderer work.** If a checkbox takes several changes, check each one. Record the result before continuing. A single benchmark at the end of a format is insufficient.

1. Before implementation, build the current `main` with `cargo build --release --locked`. Keep that binary as the original baseline. Keep the last passing release binary separately. Freeze fixture copies, including README.md, so documentation edits cannot skew results.
2. Prepare a small external runner that starts each binary with `VMD_TRACE=1`, reads stderr until `first_present`, then closes the window and waits for exit. Report missing frames, wrong files, crashes and timeouts as failures. Check one screenshot per affected scenario for readable content. An empty shell or loading screen does not count. If highlighting or images arrive later, also record time to the usable final view.
3. Use the same machine, compositor, window geometry, DPI, theme, zoom and isolated preferences. Use three warm-ups and 30 fresh processes per binary per fixture, alternating run order. Report median and p95 in milliseconds. These runs use a warm filesystem cache. Record the first launch separately. The existing timer in `src/trace.rs` starts in Rust main. Also time process launch to the trace from the runner to catch loader costs.
4. Always run the existing fixtures below. Add a representative small file for each new reader permanently. Run the affected stress cases and interaction checks alongside them. Compare each fixture separately against the previous passing build and the original baseline. For a new reader, compare the same content as a Markdown table, plain code block, or DOCX body where practical. Record the first accepted native result as its own baseline. Never compare a real render to an unsupported-file error.
5. Proposed regression limits for either timing measure are a median increase greater than the larger of **0.5 ms or 10%**, or a p95 increase greater than the larger of **1 ms or 15%**. Also flag a median crossing the **8.3 ms** single-frame goal on a fixture that previously met it. Aim for that goal on small new files. Keep larger-file results separate.
6. Repeat a flagged comparison in a quiet session. If confirmed, pause the change, inspect trace stages, fix or defer the costly part and rerun. Document any accepted exception with its measured cost and UX benefit. Keep the original baseline to detect gradual slowdowns.

| Existing fixture | What it protects |
| --- | --- |
| README.md and examples/test.md | Everyday Markdown and mixed layout |
| examples/code-early.md | Highlighting visible on launch |
| examples/test.json and examples/big.json | Small structured files and deferred layout |
| examples/ferry.docx | Archive parsing and rich text |

Record one row per change and fixture. Keep raw samples with the results.

| Change / revision | Fixture / environment | Original median / p95 | Previous median / p95 | New median / p95 | UX observation | Decision |
| --- | --- | --- | --- | --- | --- | --- |
| Pending | | | | | | |

For each change, also test the affected task using keyboard and pointer, light and dark themes, a narrow window and zoom. Verify search, selection, copy, resize and `--watch` where applicable. Update `?`, CLI help, README and desktop MIME entries as features ship. Run formatting, Clippy and tests before merging.

## Shared interaction rules

Keep navigation keys active only in normal reading mode. Search, hints and help retain their existing key handling. Keep `f` for hints, `/` for search, `t` for theme and `0` for zoom reset. Document new keys in the help overlay as each one ships.

For a whole-file grid or source view, horizontal commands always target that view. In a mixed document, wheel input targets the hovered block. Keyboard input targets the overflowing block nearest the viewport center. Show a short-lived scrollbar on the target so the user can tell what moved. Preserve offsets independently and leave surrounding prose stationary. If this feels ambiguous with two visible tables, test explicit focus before rolling it out to mixed documents.

## 1. CSV and TSV

See [Phase 1 results](CSV_TSV_RESULTS.md) for measurements and test cases.

**UX goal** — Read across a wide row without losing the column name or row identity. The current table layout divides the viewport equally among columns. That works poorly for a mix of IDs, dates and long descriptions.

- [x] **Open records.** Detect CSV and TSV by extension. Parse quoted delimiters, escaped quotes, multiline values, BOM and CRLF. Preserve empty cells and original strings such as `0012`. Show uneven rows without silently dropping fields. Report malformed input with a record number.
- [x] **Size and render the grid.** Estimate widths from a bounded sample, cap very wide cells and keep widths stable while scrolling. Index records incrementally and shape visible rows and columns plus a small margin. Allow inspection and copying of the full value even when clipped.
- [x] **Scroll horizontally.** Introduce a per-view or per-block horizontal offset, clamping, clipping and shared coordinate translation in layout, paint and hit testing. Keep vertical wheel behavior. Support trackpad X, Shift+wheel, arrows and `h/l` for one column, `H/L` for half a viewport. Repaint without relayout. Test that diagonal motion, selection and hints stay aligned.
- [x] **Make overflow discoverable.** Show a subtle edge fade only where more content exists and a thin scrollbar during interaction. Check contrast and ensure the last visible character stays legible.
- [x] **Keep context.** Pin the header vertically. Provide a headerless mode so row one remains data. Make first-column pinning optional and release it if it would obscure most of a narrow viewport.
- [x] **Find and copy.** Search across all records, reveal hits on both axes and use `f` to copy a visible cell. Check that copied values preserve embedded newlines and leading zeros.
- [x] **Optional sorting.** Sort only on request, keep equal rows stable, indicate direction and allow restoring file order. Explain how mixed numeric and text values compare. Avoid building a sort index on launch.

**Evaluate** with a headerless TSV, a quoted multiline CSV and a 100,000-row file with 100 columns. Find a far-right value, identify its row, copy it and return left. Check for width jumps, full-file scans before first paint and stalls during scrolling.

## 1.5. Large-file architecture

**UX goal** — Open a multi-million-row CSV or TSV immediately, then keep scrolling, searching and copying while background work runs. Phase 1 samples 64 records at startup but retains every record it reads. Today, `G`, a search miss or a sort can load the entire file on the UI thread.

- [ ] **Establish a baseline.** Generate reproducible 1-million and 10-million-row files outside Git. Record file sizes and benchmark the current reader within the machine's memory budget. Keep the existing wide CSV and headerless TSV in the startup suite after every change.
- [ ] **Read byte ranges on demand.** Compare read-only memory mapping with buffered reads at explicit offsets. Use buffered reads for files that may be truncated in place, including watched files. Keep byte access independent of CSV parsing so source files, logs and JSONL can reuse it.
- [ ] **Index logical records.** Start with a 64-bit byte offset every 1,024 records. Reuse the parser's quoting rules across read boundaries, including doubled quotes, CRLF and embedded newlines. Seek to the nearest checkpoint and decode forward. Test whether very wide records also need a maximum byte gap.
- [ ] **Bound the cache.** Keep decoded records and shaped cells near the viewport. Evict by bytes, accounting for long fields and column indexes. Preserve selection by record and column, and verify exact copying after eviction. Keep column widths stable during background work.
- [ ] **Build the index after first paint.** Publish checkpoints in batches and prioritize visible rows. While the total is unknown, show progress only when a command needs it. Let `G` request the last row without blocking input. Allow Esc to cancel the jump and prevent a late result from moving the user after they navigate elsewhere.
- [ ] **Search asynchronously.** Stream matches in display order. Reveal the first hit promptly, let Enter advance, and report a miss only after a complete scan. Cancel obsolete searches when the query changes. Keep the current cell visible on cancellation.
- [ ] **Sort by reference.** Build a stable ordering of row references on a worker only when requested. Preserve Phase 1 header, numeric and mixed-text behavior. Keep the previous order usable until the new one is ready. Support cancellation and restoring file order. Measure sort memory separately and use disk-backed runs if the ordering and keys exceed the sort budget.
- [ ] **Handle file changes.** Cancel workers and invalidate offsets, sorted views and cached rows on replacement or truncation. Tag results by document revision so stale work cannot overwrite a reload or a future folder switch. Test repeated `--watch` saves during each operation.

### Proposed performance targets

| Task | Target and measurement |
| --- | --- |
| Open 10 million rows | Median under 8.3 ms to a readable first frame using the startup protocol above |
| Scroll continuously | Sustain 120 FPS on a 120 Hz display. Record p95 frame time and missed frames during indexing |
| Browse and revisit distant rows | Under 100 MB of process memory excluding file-backed input pages. Report total resident memory separately |
| Jump to an indexed row | Median under 8.3 ms from input to the frame containing the destination. Measure jumps beyond the indexed range separately |
| Search and sort | Remain interactive and cancellable. Record time to first hit, full scan, sort completion, peak memory and cancellation latency |

**Evaluate** with narrow and wide rows, Unicode, quoted multiline fields crossing checkpoints, ragged records and a very long field. Compare sampled rows and copied values with a trusted CSV reader. Jump to the end before and after indexing, return to the first row and repeat until memory stabilizes. Search for a unique final value and an absent value. Cancel a sort midway and confirm the original order survives. Record results alongside the Phase 1 measurements before starting Phase 2.

## 2. Source code

**UX goal** — Jump from a terminal diagnostic to a readable line and copy the original code. Preserve indentation and existing Markdown behavior for unknown extensions.

- [ ] **Open source files.** Use an explicit extension and filename list backed by available Syntect grammars. Route recognized files directly to a source view. Preserve whitespace and provide plain monospace fallback when a grammar is unavailable.
- [ ] **Highlight incrementally.** Reuse the existing highlighter and JSON viewport layout techniques. Preserve multiline syntax state across chunks. Prioritize visible text and avoid a whole-file highlight or duplicate source copy before first paint.
- [ ] **Navigate lines.** Add a line-number gutter, `vmd path:145` and a subtle target-line highlight. Prefer an existing literal filename, including paths with colons. Keep the requested line visible after resizing and omit gutter numbers from copied text.
- [ ] **Handle long lines.** Default to horizontal scrolling by character distance. Toggle wrapping with `w`, retaining the top logical line. Keep the gutter fixed and reveal search matches horizontally. Keep continuation lines visually distinct.
- [ ] **Optional mixed-document scrolling.** Trial horizontal overflow for Markdown tables, DOCX tables and fenced code blocks separately. Preserve wrapping for ordinary prose and compact tables. Check search, hint badges and drag selection after moving each block.

**Evaluate** with Rust, Python, an extensionless Makefile, multiline comments, a very long line and a 100,000-line file. Compare opening at line one and near EOF. Check whether delayed coloring causes a distracting flash or shifts text.

## 3. YAML, TOML and XML

**UX goal** — Inspect a configuration file in its original order, then copy one value without losing comments, quoting or whitespace.

- [ ] **YAML.** Add `.yaml` and `.yml` highlighting and source ranges. Cover nested sequences, block scalars, aliases and multiple documents. Avoid expanding aliases recursively.
- [ ] **TOML.** Add tables, arrays of tables, dotted keys and multiline strings. Check that quoted keys containing dots remain distinct.
- [ ] **XML.** Highlight elements, attributes, text and CDATA. Preserve mixed content. Disable external entity resolution. Offer pretty formatting only as an explicit view if whitespace semantics can be preserved.
- [ ] **Structured copy.** Reuse JSON-style `f` hints for keys and values, including XML attributes. Define copy as the original source slice and show a short confirmation. On parse errors, retain readable source and show the location.
- [ ] **Optional folding.** Add collapsible ranges with a visible indicator and hidden-line count. Expand ancestors of search hits and keep the active line stable. Build structural indexes lazily where possible.

**Evaluate** each format independently using small real configurations, invalid input and deeply nested files. Compare highlighted source against structural views. Keep source as the default if structure makes reading slower or changes meaning.

## 4. HTML and EPUB

**UX goal** — Read local articles and books with familiar document controls. This is a static reader. Scripts, remote resources and interactive forms stay inactive.

- [ ] **HTML reading view.** Map headings, paragraphs, emphasis, links, lists, quotations, preformatted text, tables and local images into the existing document model. Decode entities, skip scripts and styles, preserve anchors and provide alt text.
- [ ] **Link navigation.** Resolve relative links against the document, constrain resource access to the intended content root, and distinguish internal jumps from user-activated web links. Provide a way back after following an internal link.
- [ ] **EPUB loading.** Reuse ZIP handling. Read the container, package manifest and spine in reading order. Render the first readable chapter with the HTML reader. Bound decompression and reject unsafe archive paths. Explain unsupported encryption.
- [ ] **Book navigation.** Use existing heading keys within chapters and provide a keyboard-accessible contents list. Load chapters on demand, follow cross-chapter anchors and preserve a logical reading location through zoom. Reserve `J/K` for files. Label chapter-only search until book-wide search is available.

**Evaluate** with a local article, missing images, a chapter link and a long illustrated book. Check reading order, return navigation and offline behavior. Compare first-chapter startup across books with the same opening chapter and different total sizes.

## 5. ODT

**UX goal** — Give OpenDocument users the same reflowed reading experience as DOCX.

- [ ] **Open the archive.** Read bounded `content.xml` and required styles using the existing ZIP and XML dependencies. Share archive utilities with DOCX only where the rules match. Handle corrupt and encrypted files clearly.
- [ ] **Map content.** Convert paragraphs, outline levels, spans, explicit spaces, tabs, line breaks, lists and links into native blocks. Resolve inherited styles with cycle limits.
- [ ] **Tables and images.** Bound repeated rows and cells before expansion. Render embedded pictures through the existing image pipeline. Keep useful text or placeholders when an object cannot render. Verify temporary media cleanup on reload and exit.

**Evaluate** using equivalent DOCX and ODT fixtures with headings, tables, lists and pictures. Compare reading order, search and copied text. Document differences in pagination and unsupported objects. Recheck DOCX startup after every shared archive change.

## 6. Open folders and switch documents

**UX goal** — Browse a folder without leaving the keyboard or reopening the window. Keep direct file launches fast even inside huge directories.

| Command | Behavior |
| --- | --- |
| `vmd .` or `vmd ~/Documents` | Open the first successfully readable supported file in natural filename order |
| `vmd report.docx` | Open immediately and discover siblings on the first navigation request |
| `J` / `K` | Next / previous readable document, wrapping at either end |
| `j/k`, `g/G`, `[/]` | Retain vertical scrolling, top/bottom and heading navigation |

- [ ] **Unify format dispatch.** Use one registry for direct opens, folder candidates and reloads. Preserve explicit flags, stdin behavior and literal filenames. Keep reader initialization lazy. Benchmark this refactor separately.
- [ ] **Open a directory.** Scan one level, skip hidden entries, subdirectories, special files and unsupported extensions. Sort naturally with a deterministic tie breaker (`2.md` before `10.md`). Parse candidates in order until one opens. Do not preload every file. Report an empty or unreadable folder clearly.
- [ ] **Switch in place.** Reuse the window, fonts and glyph cache. Prepare the replacement before changing the current document. Skip failed candidates with a bounded single pass and keep the current view if none succeeds. For a single readable file, stay in place and show a brief message. Refresh the listing when entries disappear or the user reaches a boundary. Disable navigation for stdin and while typing in search or hints.
- [ ] **Preserve context.** Keep zoom and theme. Remember vertical position and horizontal offsets per file for this session, clamping after edits. Clear stale selections, search matches, hints and pending anchors. Reset to the top on first visit.
- [ ] **Show position.** Display `report.docx — 3/17 — vmd` in the title. Count supported candidates without opening them all. Remove known failures from the count. Test a brief filename toast on switch and omit it if it obscures the first line or distracts during rapid navigation.
- [ ] **Handle background work.** Retarget `--watch` to the active file, release old media and ignore stale watcher, image and highlighting events. Bound caches across long browsing sessions. Check that repeatedly pressing `J/K` cannot display a previous file's content.

**Evaluate** in mixed folders with 1, 100 and 10,000 entries, including hidden files, corrupt archives and unreadable candidates. Compare direct-file launch in small and large folders, folder launch to first readable frame, and keypress to first frame of the new file. Track switch median and p95 separately from startup. Cycle through 100 documents twice and check memory, file handles, scroll restoration and watcher cleanup. Avoid speculative preloading unless measurements show a real need.
