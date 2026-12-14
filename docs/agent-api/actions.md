# Agent API action catalogue

Every user action in Rail Graph, with the agent-side target that covers it. The rows come from the action inventory (`thoughts/plans/agent-mcp-api/action-inventory.md`), which gives the source location of each action.

Target forms:
- `<Group>Op::<Variant>`: a data op in `core/src/ops/`, applied through `project_state::commit`. `A + B` means one batch with both ops.
- `UiAction::<Variant>`: a view or app action forwarded to a window (`core/src/ui_actions.rs`).
- `hook:<name>`: an automatic effect that runs as a commit hook.
- `tool:<name>`: a read-only or history tool with no op of its own.
- `limit: <reason>`: not exposed to the agent, with the reason.

Every op variant is implemented. A `ProjectOp` runs on its own, never in a batch with other ops.

Revs, ids, batches and paging:
- Revs and graph ids belong to one app session. Each session picks an epoch: its revs start at `epoch × 1,000,000,000` and its node and edge generations at `epoch × 1,000,000`, so a rev, `since_rev`, cursor or `node:N@G`/`edge:N@G` id kept from before an app restart is refused as from another app session instead of naming whatever sits at that index now. (Epochs are random below 4,294, so two sessions share one by chance about once in 4,293.)
- Within one batch every op resolves ids against the generations from before the batch. An op that names a node or edge an earlier op of the same batch removed, added into or re-joined fails as stale, and the whole batch rolls back. Renaming a station earlier in the batch keeps its id valid.
- A commit that removes a node or edge gives its slot a new generation, also when a station of the same name, a junction or an edge between the same nodes takes the slot in the same commit, so the old id fails as stale.
- Every read of project data (`get_project_summary`, `list_nodes`, `list_sections`, `list_station_sections`, `list_lines`, `get_line`, `list_views`, `list_folders`, `get_settings`, `get_legend`, `get_undo_history`, `get_journeys`, `get_conflicts`, `get_station_crossings`, `export_nimby_timetable`) returns `rev`, read under the same lock as the data. Write tools (`edit_*`, `import`, `apply_ops`) and `undo` and `redo` require `expected_rev`: pass the `rev` of the reads the write is based on (for `undo` and `redo`, the `rev` of `get_undo_history`). A call without it is refused, and at another rev the call fails, changing nothing, so an agent never undoes a step the owner made after its read. `solve_timetable` returns the `rev` it solved at for this. `manage_projects`, `export_project` and `restore_from_trash` take no `expected_rev`.
- Heavy commits (imports, automatic layout) run on a copy of the project and are swapped in afterwards. When another commit lands while one runs, it starts again on a new copy; after two such races the third attempt runs under the project lock, so it always completes while the owner's edits wait for it. `expected_rev` is checked once, when the call arrives: commits that land while a heavy commit runs make it retry on the current project, not fail. It applies nothing when the MCP request was cancelled or the agent API stopped before the swap, or when another project was opened while it ran (no retry then).
- `list_nodes`, `list_sections`, `list_station_sections`, `get_journeys`, `get_conflicts`, `get_station_crossings` and `export_nimby_timetable` page with `limit` and `cursor` and return `next_cursor` (`<tool>:<filters>:<data rev>:<offset>`, where `<filters>` is a hash of every parameter but `limit` and `cursor`). The data rev moves like `rev`, except on commits that are not undoable (display options, folder collapse, the sort-mode flip at drag start), which change no list. A cursor is refused once project data has changed since its list was read, when it is passed to another tool or with other filters, and when its offset is past the end of the list; start again without one. `list_lines`, `list_views`, `list_folders`, `list_projects` and `list_trash` return everything at once.
- Read DTOs carry the NIMBY sidecar fields: `list_nodes` gives `platform_details` (`name`, `length_m`, `arrive_from`) and, for junctions, `grade_separated`; `list_sections` gives `blocks` (`at_km` from the section's `from` node, `track`, `direction`, `signal_id`); `get_line` gives `external_id`, `train_length_m`, `min_turnaround_s` and `fleet_in_save`; `get_settings` gives `auto_layout_enabled`.
- `list_station_sections {limit?, cursor?}` lists the station-to-station chains a sidecar section names, matched the way the sidecar import matches them (stations that are not passing loops, or that have a NIMBY id, joined through passing loops and junctions only): `from`, `to`, their names and NIMBY ids (`from_external_id`, `to_external_id`), the section ids in order from `from`, and `distance_km`.

The parity tests in `src-tauri/src/agent_api/parity.rs` read this table: every row must name an existing op, `UiAction` variant, commit hook or registered tool, or give a limit with a reason. They also check that every op group and `UiAction` variant can be sent through a registered tool, and that every default keyboard shortcut maps to a `UiAction`, an op or a tool.

Ops and view actions with no UI action of their own (agent-only):
- `LineOp::ShiftLine`: moves a line's auto-schedule departures by a number of seconds, one direction or both; both directions also move its manual departures.
- `UiAction::CenterOn`: centres the active view on a node or section, as Follow agent does.

Scheduling tools (agent-only):
- `solve_timetable {line_ids, period_s?, offset_bounds?, dwell_bounds?, supplement_bounds?, min_turnaround_s?, fixed_lines?, time_limit_s?}` runs a periodic timetable (PESP) solver on a copy of the project and applies nothing. Per line and direction it picks a departure shift (`offset_bounds.max_shift_s`, default half the headway), extra dwell at stops (`dwell_bounds.max_extra_s`, default 120 s) and running-time supplements per leg between stops (`supplement_bounds.max_percent` of the leg's running time, default 10). The single-track, shared-track, headway, block, platform, junction and meet rules of `get_conflicts` must hold between every pair of trains of the lines in `line_ids` and `fixed_lines` (held as they are; a stop with alternative platforms is not held to its platform, since which train takes which platform is settled across all trains, so check the result with `get_conflicts`), and each line turns at a terminus in at least its `min_turnaround_s` (from the line, else the request, else 300 s). The solver does not model path blocks: check `path_blocked` with `get_conflicts`. Every line's frequency must divide `period_s` (default: their least common multiple). `time_limit_s` defaults to 30 and is at most 600.
- One solve runs at a time; a second call while one runs returns a `busy` error.
- It returns `status`: `optimal`, `feasible` (the time limit stopped the proof with every rule holding), `infeasible` (proven impossible within the bounds) or `unresolved` (the time limit stopped it with rules still broken). It also returns `ops` (`LineOp::ShiftLine` per direction, `LineOp::SetWaitTime`, `LineOp::SetSegmentDuration`) in the shape `apply_ops` takes, so they go through unchanged as one undo step, `fleet` per line (`ceil(cycle / headway)`, where the cycle includes the layovers at both termini) and `unresolved`: each rule the timetable still breaks, with its section or node, lines, directions and seconds of slack. With `infeasible` or `unresolved`, `ops` give the least-slack compromise. `current_slack_s` and `slack_s` sum the broken seconds before and after. `rev` is the rev it solved at: pass it to `apply_ops` as `expected_rev`, so a proposal never applies twice or over a timetable that changed meanwhile. `unchanged` is true when `ops` is empty, so the proposal is the starting timetable, with a `note`: with `unresolved` no improvement was found within `time_limit_s` (retry with a longer limit or wider bounds), with `infeasible` the starting timetable already has the least slack the bounds allow, and with `optimal` or `feasible` it already keeps every rule.
- Limit: the solver works on the base periodic pattern only (each line's auto schedule). Peak extras, night thinning and manual departures are not optimised, and lines in manual schedule mode are refused. After applying a proposal, run `get_conflicts` with `day: "week"` (the whole week, which covers the manual departures) to validate it: its `total` and `counts_by_type` count every conflict of the week whatever the `cap`, and `group: true` sums them up by place and line pair.
- `export_nimby_timetable {line_ids?, since_rev?, changed_only?, limit?, cursor?}` returns the timetable of lines imported from NIMBY Rails, keyed by NIMBY line id, for writing back into the save. It returns JSON and writes no file. Each line has:
  - `template`: `[arrival, departure]` seconds from the run start per NIMBY stop index, waypoints included
  - `runs`: by schedule id, then shift id, `[run index in the shift, departure]`. The departure is from the run's first stop in local week seconds (Monday 00:00 is 0, the schedule's `tz_delta_s` already added), or `null` when the run's manual departure was removed.
  - `changed`, `template_changed` and `departures_changed`, compared with the import, or with the project at `since_rev`
- `rev` is the rev the export read. Pass it as `since_rev` next time. `since_rev` must not be ahead of the project, before it was opened, older than the last 256 changes to lines (`EXPORT_HISTORY_DEPTH`), or from another app session. The first page lists in `not_exportable` (at most 50; `not_exportable_total` counts them all), with names and reasons, lines made in Rail Graph, lines imported before the export existed or updated in place, and later lines with a NIMBY id an earlier line exports. Pages hold up to `limit` lines (default 10, at most 500) and end before the whole result passes 30,000 bytes of JSON (a page's first line always goes in). MCP clients cap the tool output they read (Claude Code at about 25,000 tokens by default), and rmcp sends a result twice, as text and as `structuredContent`, so a page reaches the client as about 60 KB. The whole NSB network is 344 KB, so it takes many pages; `changed_only`, `since_rev` and `line_ids` narrow it.
- Shift continuity: a NIMBY shift chains the runs one train makes, often of several lines, and lines are retimed one by one. The first page lists in `broken_shifts` (at most 50; `broken_shifts_total` counts them all) each pair of runs in a row of a shift, involving a requested line, where the earlier run now arrives at its last stop after the next run is due at its first stop, later than at import: `schedule_id`, `shift_id`, `run_index` and `line`, `next_run_index` and `next_line` (NIMBY ids), `gap_s` (negative) and `imported_gap_s`. Runs of lines imported before the run's stop range was recorded, runs that wrap past the line's last stop, and runs whose departure is gone are not checked.
- How changes map onto NIMBY. A route's timing changes (running times, dwells) move the stops it reaches, and the waypoints and depots between them keep their place in proportion. The forward route's departure from its first stop is fixed, so a longer first dwell starts the run earlier. A run covers both directions, so the return half moves by the return schedule's shift against the forward one, plus whole headways when it would leave before the train arrives. Shifting one direction therefore changes the dwell where the line turns. Each run moves with what the import put it in: the forward or return auto schedule (by the change of its first departure) or a manual departure (by the change of its time).
- Limit: departures added in Rail Graph and changes of headway, days, last departure or schedule mode are not exported. Changes to the return manual departure of a run that covers both directions are not exported either, because the run leaves with its forward departure.

View and app action notes:
- `ui_action {window?, action}` sends a `UiAction` to a main window (default: the focused one, else the one focused last); a window that is not open is an error. The window runs it as the owner's own shortcut or click would, switching to the tab or showing the sidebar the action needs first, and answers with the action's number (`seq`): ok, or the error that stopped it (no main window, a refused shortcut rebind). The tool waits up to 2 s for the answer and returns the window's error, or a timeout error when none comes. Only actions a window confirmed go to the activity log. UI actions never change project data, and update checks (P15) and crash reporting (P16) are not UI actions: only the owner changes them.
- `get_ui_state {window?}` returns what a main window shows: active tab and tabs, viewport, infrastructure edit mode, selection, open editors, day filter, time marker, sidebar and Follow agent. Windows report it at most every 100 ms.
- `agent_status {message, focus?}` shows a status message in the sidebar footer and the activity log. Agent commits, file-level project changes (duplicate, import, export, delete, restore), undo and redo, and UI actions also go to the log (last 200 entries). Objects a commit touched stay highlighted for 3 s in both canvases; with Follow agent on, the active view pans to the focus or the first touched node or section.
- Keyboard shortcuts work per view: `]` and `[` change the time scale in graph views (V14) and the selection spacing in the infrastructure view (L7, L8). Create view (V7) is Cmd/Ctrl+Shift+V by default; Cmd/Ctrl+Shift+N opens a new window (A1). Saved shortcut settings keep their own bindings.
- C2 takes the `time`, `node1`, `node2` and `position` of a conflict from `get_conflicts`; the graph view zooms to the matching conflict in its list.
- `list_nodes`, `list_sections` and `list_station_sections` page with `limit` and `cursor` like the other paged tools.
- `get_conflicts` covers one day: the day named in `day`, or Monday when the call names none, and the result then says so in `day` (`"monday"`) and `note`. Pass `day: "week"` for the whole week. Grouped calls (`group: true`) follow the same rule.
- `get_conflicts` reports nine types: `head_on`, `overtaking`, `block_violation`, `platform_violation`, `invalid_meet`, `platform_too_short`, `headway`, `junction` and `path_blocked`. `invalid_meet` is a meet on single track (a station crossing, or two trains standing at one station where one arrived on the single-track section the other leaves on) at a station that is no passing loop and has fewer than two platforms (a junction is a passing place when one of the two trains arrives there over, or leaves on, a section with two or more tracks), with both trains on one platform (reported once, as `invalid_meet`, not also as `platform_violation`), or with a train longer than its platform (when both lengths are known). `platform_too_short` is a stop (a wait, or a journey's first or last station) at a platform shorter than `Line.train_length_m`. It is reported only while the project setting Check platform length (P24) is on, and only then are meets checked against train lengths: the track beside a platform can be longer than the platform. A stop can name alternative platforms (a NIMBY stop lists them after its platform): it takes the first of its platform and alternatives that no train before it holds, so `platform_violation` means every one was held. A train passing through a station inside a leg, such as a passing loop, takes the track for its direction by the project's track handedness and has the station's other tracks as alternatives. A meet is valid when the two trains can stand on different platforms among their own and their alternatives. `headway` is two same-direction trains on one track of a section that is not single track, entering or leaving closer than the minimum headway (P21). On a section inside a path block of either train's line, headway is judged only on the open track both run on: where their track segments have the same id and the follower's segment is in no signal block that waits for it. There, single track or not, the follower conflicts when it ends that stretch less than the minimum headway behind the train ahead and has not fallen back along it. A follower that falls back after joining the other's track, as a train starting from a stand does, is held only where the tracks join. The same applies to two trains whose order swaps on the section away from the track they share. `time` and `position` are where the stretch ends. `overtaking` is one train passing another on track both run on, single track or not: it enters the section after the other and leaves it before the other, and it is behind the other where their tracks join and ahead where they part. Where both lines have track segments on the section (`Line.path_segments`), the shared track runs from the first to the last place their segment ids match, and trains on segments with no id in common never overtake. Without segments it is the whole section. Along the section a train that starts from a stand speeds up at 0.9 m/s² (`STAND_ACCELERATION_M_S2`), then keeps the speed that fits the booked time over the section's length. Any other train keeps an even speed: a stop at the end is in the booked time, and the train slows down for it mostly where the track to its platform has left the track other trains run on. `journey1` is the train passed and `journey2` the train passing it, and it is reported inside path blocks too. `junction` is two trains through a junction that is not grade-separated, less than the junction clearance (P22) apart, that merge onto one track or run opposite ways on one section to or from different sections on the other side. On two tracks of that section, opposing movements conflict only when their paths cross for the project's track handedness, judged from the junction's and its neighbours' positions (without positions they are taken to cross). On a section with `blocks`, same-direction trains conflict only when they hold one block at once, and the headway time does not apply there. `path_blocked` is a train waiting at a NIMBY path signal (`Line.path_blocks` and `Line.path_segments`, from the sidecar's `lines[].path_blocks` and `lines[].path_segments`). The game reserves track in segments, each with a NIMBY id, and two trains hold each other up only on segments with the same id. Passing a signal, a train needs every segment of the signal's block (`path_blocks[].segments`) that it reaches, except segments marked `alt` (track near a stop with alternative platforms, where the game picks a free platform): it holds those but never waits for them. A segment that runs from a line's last stop pair into its first one in the other direction (track a train holds while it turns at the terminus) counts on both directions, up to and from the terminus. Another train holds a segment from when it passed the last of its own signals before the segment's middle, when that signal's block covers the segment, or else from when its head enters the segment, until its tail has left it: its head is `Line.train_length_m` past the segment's end (the segment's end itself when the length is unknown), after any stop in between. While a train stands at a stop its line lists in `Line.stop_segments` (from the sidecar's `lines[].stop_segments`), it holds exactly those segments: from arriving there until its tail leaves them after departing, through a layover at the end of its run, and from arriving at its first stop; track it does not stand on there it lets go of on arriving, or takes on departing. For a line without them, a train standing at the end of its run keeps the track it stands on until it leaves that stop, and a train starting its run holds the track at its first stop from arriving there, except track marked `alt`, which it lets go on arriving and takes on leaving: a train standing out a layover keeps only the other track under it. A segment that is a point at a station is held while the train stands there. The train waits until the last segment held when it reaches the signal is released, and a train ahead that holds one of the segments holds it until it has left every one. At a stop after its first where its line lists the track it stands on and none of its signals reserves that track (the block before the stop ends at a block balise), a train waits where its head reaches that track until every other train standing on it at that station has left: trains standing there hold it from arriving until their tail has left the stop. Trains running over that track do not hold it up, as past a balise trains follow each other freely. Blocks without segments are not checked. The conflict names the waiting train first (`journey1`, `line1`) and the train it waits for last second, `time` is when it reaches the signal, `overlap_s` is the wait (reported from the `minimum_path_wait` setting, 20 s by default, up to an hour), and `edge`, `node1`, `node2` and `position` place the signal. `block_violation` conflicts on a section inside a path block of either train's line are not reported when the block has a segment to wait for: the path block check judges that track. For the same reason `platform_violation` and the dwell meets of `invalid_meet` at a station are not reported between two trains whose lines both list where their trains stand (`Line.stop_segments`), and a `junction` conflict is not reported when each train arrives and leaves over sections inside its line's path blocks. `platform_too_short` is reported either way.
- Each conflict names `line1`/`line2` (`line:<uuid>`), `direction1`/`direction2` (`forward` or `return`) and `overlap_s`, the seconds the two occupations overlap (with the headway or clearance added for `headway` and `junction`). Detection always covers the whole requested period and counts conflicts as it finds them, without keeping them: `total` and `counts_by_type` count every matching conflict. The paged list holds up to `cap` of them (default 9,999, at most 200,000), `listed` says how many, and `truncated` is true when that is fewer than `total`; the conflict list in the app keeps 9,999. `group: true` returns one row per type, section (or node), line pair and directions with `count`, `first_time` and `period` (the gap between occurrences that at least half of the gaps share, null when irregular), and `conflicts`, every matching conflict; `total` and `counts_by_type` then count groups, and `cap` and paging apply to the groups.

Infrastructure and layout notes:
- I8 is one op: `InsertJunctionOnEdge` with `connect_to` set to the selected node.
- The station, track and junction editors save only the fields the user changed, as ops on the id the editor opened with; a save after the object was deleted fails as stale and the editor shows the error. Default platforms (I14), new connections (I15) and junction routing rules (I19) apply at once, each as one undo step.
- Renaming a station (`EditStation` with a name) keeps its id.
- Station drags (L2, L3) show a local preview and commit one `SetPositions` on release.
- `auto_layout_enabled` (L1) is a project setting (`ProjectSettings.auto_layout_enabled`, default on).
- `LayoutOp::AutoLayout {scope, geographic}` lays the graph out. `scope` is `all` (every node) or `unpositioned` (nodes with a position away from the origin stay). `geographic` omitted lays it out from station coordinates (`StationNode.lonlat`) when at least two stations have them and schematically otherwise. `true` always uses coordinates and fails with fewer than two such stations. `false` always lays it out schematically.
- The geographic layout projects each station's longitude and latitude with Web Mercator, north up, scaled so the median section between two stations with coordinates is one default node distance (`default_node_distance_grid_squares` grid squares). With two or more kept stations that have coordinates, it fits the scale and offset to them, so new nodes land beside them. Passing loops, junctions and stations without coordinates sit on the straight line between the nodes on either side, by section distance (equally spaced when a section has none), or at the mean of their placed neighbours. It then spreads the layout until stations are at least one node distance apart and loops and junctions half of one. Neighbouring nodes keep their bearing to each other while it spreads. The same graph always gives the same layout.
- To lay out an existing NIMBY project geographically, apply a sidecar whose `stations[]` carry `lonlat` (`ImportOp::ApplySidecar`), then run `LayoutOp::AutoLayout`.
- The hooks `topology_relayout` (L10) and `view_regeneration` (V25) run inside the commit that changes the graph's nodes or edges (a node added, removed or renamed, or an edge added, removed or reconnected, also within one batch that keeps the counts), so they share its rev and undo step. Imports are such commits; a NIMBY import that builds infrastructure keeps its coordinate layout (the relayout skips commits whose ops laid the graph out), and views still follow the new graph.

Folder, view and settings notes:
- `FolderOp::ReorderItem {item, target, placement}` places a line or folder before or after `target`, in `target`'s folder, at the midpoint of the sort indices on either side. It switches the line list to manual order when it isn't (S13).
- Starting a drag in the line list (S15) is `SettingsOp::StartManualSort`, which is not undoable. `SettingsOp::SetLineSortMode` from the sort buttons (S11) is undoable.
- The hook `sort_index_init` (S16) runs inside the commit that switches the line sort mode to manual: every line and folder without a sort index gets its position in the manual-order tree. It runs inside the same undo step, or none for the drag-start switch.
- Folder collapse (S10) and display options (P8-P10) are not undoable.
- Creating a view (V10, V11) returns the new `view:<uuid>`; the window that asked opens it as a tab once the change reaches it.
- Settings changes from one window to one field within 300 ms are one undo step (coalesce key `settings:<field>`). `auto_layout_enabled` is `LayoutOp::SetAutoLayoutEnabled`.

Project, trash and import notes:
- `ProjectOp::New`, `Load` and `SaveAs` replace the open project: one `project-changed` event of kind `replace` that every window applies, the one that asked included, and the undo history is cleared. When an agent asks for one, the app first shows the owner a dialog naming the agent, the open project and the project it would open, and the tool waits up to 2 minutes: Keep my project, or no answer, refuses it with an error and changes nothing. The owner's own New, Load and Save As ask nothing.
- `Duplicate`, `ImportProjectFile`, `ExportProjectFile`, `DeleteProject` and `RestoreFromTrash` work on saved files and leave the open project and its undo history alone. Their result names the project as `project:<uuid>`.
- `ExportProjectFile` writes a temporary file beside the target and renames it over the target, so a failed write leaves the target as it was. A file it replaces is first copied to `<app data>/trash-files/<unix seconds>.<n>.<file name>` and purged with the trash after 30 days; restore it by hand from there.
- `DeleteProject` moves the file to `<app data>/trash/<id>.<unix seconds>.rgproject`; entries older than 30 days are purged when the app starts. The open project can't be deleted. An agent's delete needs no confirmation; the Project Manager asks before it deletes. The Project Manager lists the trash with a Restore button per project (PM9, PM10).
- File paths: the owner picks them in a file dialog, and any file is allowed. An agent's paths must sit under a folder listed in Settings > Application (P20; none by default, so file tools are refused); they are canonicalized first, must name regular files, and imports read at most 256 MiB (`IMPORT_MAX_BYTES`).
- `ImportOp::ImportNimby {path, options}` builds stations and tracks from the selected lines and lays them out from the stations' coordinates, then adds the lines with their schedules, in one undo step. `options` picks the lines and either pass; the import window runs one pass per import, as its two modes did (M4, M5). Each imported station keeps its NIMBY coordinates (`StationNode.lonlat`, longitude and latitude). The coordinate layout is the geographic layout (see `LayoutOp::AutoLayout` below) and keeps positioned nodes. An export with fewer than two stations with coordinates falls back to the importer's spine layout, the BFS layout, never the MIP solver.
- `ImportOp::ImportCsv {path, config}` takes the mapping `analyze_csv` returns (M11-M16 are its fields).
- A NIMBY import keeps the game's ids: `Line.external_id` (NIMBY line id), `Line.external_template` (arrival and departure seconds from the run start, one pair per NIMBY stop), `RouteSegment.external_stop_idx` (the NIMBY stop a leg's last segment arrives at; a leg's run time follows the times the game gives its waypoints, each edge taking the time between its ends by distance, with a wait at a waypoint on the station or passing loop within 700 m of it), `Line.external_departures` (every run of the line with its local week-relative departure and `{schedule_id, shift_id, run_index}`) and `ManualDeparture.external_ref` (the run a manual departure came from).
- On a turnaround line, the train of an imported run stands at the end of each direction until it leaves there again by its own shift: the run's next half, or the shift's next run (`run_index + 1`) when that run is on the same line and starts at that station within 3 h. A train that goes elsewhere (another line, a depot, or a run from another station), or that moves through stops with running time between them before it leaves, such as a depot visit, keeps the stand the export books. Journeys of lines without imported runs, and runs the journeys no longer match, stand until the line's first opposite-direction departure from the same station and platform within 3 h. These stands are what the graph draws and what the platform, meet and path-block checks hold.
- A NIMBY stop's `areas` list the platforms the train may use at that visit: the first is its platform and the rest are alternatives, for both directions of a turnaround line. `options.update_existing` keeps a wait changed since the earlier import and takes the export's wait everywhere else, and adds no new line that no schedule of the export runs (a fresh import adds those too).
- `ImportNimby` takes an optional `sidecar_path`: an infrastructure sidecar, schema v1 (`docs/agent-api/sidecar-schema-v1.md`). Its sections apply after the infrastructure pass and before the lines pass, so lines route over the split edges; its through routes (`sections[].via`), platforms and lines apply after the lines pass, in that order. A sidecar whose `source.export_clock_epoch_s` differs from the export's `clock_epoch_s` gives a warning. Any `schema` or `version` other than `nimby-railgraph-sidecar` v1 is refused before anything changes.
- `ImportOp::ApplySidecar {path}` applies a sidecar to the open project. Lines on a split edge run over both halves in travel order, keep their wait at the original stop, and get track choices that fit the new tracks. New loops and junctions sit between their neighbours, so the layout stays. There is no export to compare, so there is no clock check.
- Sidecar results carry `warnings` for what was not applied: sections whose stations are missing or that map to no chain of edges through loops and junctions, km values that disagree with the project's distance by more than 10 %, blocks on a track the section lacks, and sidecar stations, platforms and lines the project does not have. Both paths are checked against the file roots.
- Sidecar limits in v1: `arrive_from` is stored on `Platform.arrive_from` and not enforced (there is no per-platform direction model yet); sidecar platforms are matched to the platforms lines use and never added; a junction's branch edge is added only when the importer built the branch station, with a length taken from a direct edge to that station when there is one.

| id | action | kind | target |
|---|---|---|---|
| PM1 | Open Projects window (button / `manage_projects` Cmd/Ctrl+Shift+M) | app/window | UiAction::OpenProjectManager |
| PM2 | List saved projects (on open) | view-only (read) | tool:list_projects |
| PM3 | New project (name dialog → Create) | data-changing (replaces project) | ProjectOp::New |
| PM4 | Load project (row folder icon; disabled for active) | data-changing (replaces project) | ProjectOp::Load |
| PM5 | Save As (copy current project under new name + new id, then switch to it) | data-changing | ProjectOp::SaveAs |
| PM6 | Duplicate a saved project | app/window (file-level, current project untouched) | ProjectOp::Duplicate |
| PM7 | Import `.rgproject` file into library | app/window (file-level) | ProjectOp::ImportProjectFile |
| PM8 | Delete project (confirm dialog; disabled for active; moves the file to the trash for 30 days) | destructive, app/window (file) | ProjectOp::DeleteProject |
| PM9 | List deleted projects (Trash section of the Project Manager) | view-only (read) | tool:list_trash |
| PM10 | Restore a deleted project (Trash section, Restore) | app/window (file-level) | ProjectOp::RestoreFromTrash |
| EX1 | Export a saved project to a `.rgproject` file (save dialog) | app/window (no state change) | ProjectOp::ExportProjectFile |
| I1 | Open Add Station window (toolbar / `add_station` Cmd/Ctrl+Shift+S) | view-only | UiAction::OpenAddStation |
| I2 | While Add Station open: click canvas/track to set placement point/segment | view-only | UiAction::SetStationPlacement |
| I3 | Right-click placement preview to clear it | view-only | UiAction::ClearStationPlacement |
| I4 | Add single station (name, passing loop, platforms, optional connect-to) | data-changing (graph, maybe lines) | InfraOp::AddStation |
| I5 | Add stations in batch (quick-entry rows: name, distance, passing loop; shared platforms and tracks; connect-to) | data-changing (graph) | InfraOp::AddStationsBatch |
| I6 | Toggle Add Track mode (`add_track` Cmd/Ctrl+Shift+T) | view-only | UiAction::SetEditMode |
| I7 | Add Track: click station A then station B | data-changing (graph) | InfraOp::AddTrack |
| I8 | Add Track: click a track segment (inserts junction at midpoint, splits edge, connects selected node) | data-changing (graph + lines) | InfraOp::InsertJunctionOnEdge |
| I9 | Toggle Add Junction mode (`add_junction` Cmd/Ctrl+Shift+J) | view-only | UiAction::SetEditMode |
| I10 | Insert junction on clicked track (opens junction editor) | data-changing (graph + lines) | InfraOp::InsertJunctionOnEdge |
| I11 | Open station/junction editor (double-click or right-click node/label) | view-only | UiAction::OpenNodeEditor |
| I12 | Open track editor (double-click or right-click track, only in EditMode::None) | view-only | UiAction::OpenTrackEditor |
| I13 | Save station: name, passing loop, platforms (add/rename/remove in `src/components/platform_editor.rs:55,68,83`) | data-changing (graph) | InfraOp::EditStation |
| I14 | Station editor: set default arrival/departure platform per connected track | data-changing (graph), applied at once | InfraOp::SetTrackDefaultPlatform |
| I15 | Station editor: add connection to another station | data-changing (graph), applied at once | InfraOp::AddTrack |
| I16 | Delete station (editor Delete → confirmation with affected lines and bypass info) | destructive (graph + lines) | InfraOp::DeleteStation |
| I17 | Save track: track count, per-track direction (`src/components/track_editor.rs:34,58,71`), distance (`edit_track_child.rs:120`) | data-changing (graph + lines) | InfraOp::EditTrack |
| I18 | Delete track (no confirmation) | destructive (graph + lines) | InfraOp::DeleteTrack |
| I19 | Save junction: name, routing rules (toggle allowed/forbidden per from→to pair, `src/components/routing_rule_editor.rs:108`) | data-changing (graph) | InfraOp::EditJunction |
| I20 | Delete junction (no confirmation) | destructive (graph + lines) | InfraOp::DeleteJunction |
| I21 | Select nodes: click to toggle, drag box-select, click empty to clear | view-only | UiAction::SelectNodes |
| I22 | Add platform to each selected station (toolbar / `multi_select_add_platform`, unbound by default) | data-changing (graph) | InfraOp::AddPlatformToNodes |
| I23 | Remove last platform from each selected station (keeps ≥1) | data-changing (graph) | InfraOp::RemovePlatformFromNodes |
| I24 | Add one track to every existing edge between selected stations | data-changing (graph + lines) | InfraOp::AddTrackBetween |
| I25 | Remove one track from every edge between selected stations (keeps ≥1) | data-changing (graph + lines) | InfraOp::RemoveTrackBetween |
| I26 | Delete selected stations (toolbar / `multi_select_delete` Backspace → confirm) | destructive (graph + lines) | InfraOp::DeleteNodes |
| L1 | Toggle Auto Layout. Turning it on relayouts the whole graph, from station coordinates when at least two stations have them | data-changing (graph positions) | LayoutOp::SetAutoLayoutEnabled + LayoutOp::AutoLayout |
| L2 | Drag a single station (only while its editor is open). Grid snap on release | data-changing (graph) | LayoutOp::SetPositions |
| L3 | Drag the multi-selection | data-changing (graph) | LayoutOp::SetPositions |
| L4 | Rotate selection clockwise (`multi_select_rotate_cw` `.`) | data-changing (graph) | LayoutOp::RotateNodes |
| L5 | Rotate selection counter-clockwise (`,`) | data-changing (graph) | LayoutOp::RotateNodes |
| L6 | Align selected stations (`/`) | data-changing (graph) | LayoutOp::AlignNodes |
| L7 | Increase spacing (`]` in the infrastructure view) | data-changing (graph) | LayoutOp::AdjustSpacing |
| L8 | Decrease spacing (`[` in the infrastructure view) | data-changing (graph) | LayoutOp::AdjustSpacing |
| L9 | Set label position for selected nodes (8 directions or Auto) | data-changing (graph) | LayoutOp::SetLabelPosition |
| L10 | (automatic) Relayout when topology changes and Auto Layout is on: with station coordinates only the nodes without a position are placed, otherwise the whole graph is laid out schematically | data-changing (graph) | hook:topology_relayout |
| L11 | (automatic) Coordinate layout after a NIMBY import with infrastructure creation (part of the import op) | data-changing (graph) | ImportOp::ImportNimby |
| S1 | Create line (button / `create_line` Cmd/Ctrl+Shift+L). Adds a "Line N" line and opens its editor | data-changing (lines) | LineOp::CreateLine |
| S2 | Open line editor (double-click line header or menu "Edit") | view-only | UiAction::OpenLineEditor |
| S3 | Open line editor on the Schedule tab by double-clicking a train path in a graph view | view-only | UiAction::OpenLineEditor |
| S4 | Toggle line visibility | data-changing (lines) | LineOp::SetLineVisible |
| S5 | Duplicate line | data-changing (lines) | LineOp::DuplicateLine |
| S6 | Delete line (confirm; undoable) | destructive (lines) | LineOp::DeleteLine |
| S7 | Create folder (name + colour; Enter or Create) | data-changing (folders) | FolderOp::CreateFolder |
| S8 | Edit folder (name, colour) | data-changing (folders) | FolderOp::EditFolder |
| S9 | Delete folder (confirm; child lines and subfolders move to parent) | destructive (folders + lines) | FolderOp::DeleteFolder |
| S10 | Collapse/expand folder (persisted in `LineFolder.collapsed`) | data-changing (folders, not undoable) | FolderOp::SetFolderCollapsed |
| S11 | Set line sort mode: Added Order / Alphabetical / Manual | data-changing (settings) | SettingsOp::SetLineSortMode |
| S12 | Drag line/folder onto a folder header (move into folder) | data-changing (lines or folders) | FolderOp::MoveItem |
| S13 | Drag line/folder before/after an item (reorder) | data-changing (lines/folders + settings) | FolderOp::ReorderItem |
| S14 | Drag line/folder to the empty list area (move to root) | data-changing | FolderOp::MoveItem |
| S15 | Start dragging a line/folder (switches sort mode to Manual even if the drop is cancelled) | data-changing (settings, not undoable) | SettingsOp::StartManualSort |
| S16 | (automatic) Assign `sort_index` to every unsorted item when mode becomes Manual | data-changing (lines, folders) | hook:sort_index_init |
| S17 | Rename line | data-changing (lines) | LineOp::SetLineField |
| S18 | Set line code | data-changing | LineOp::SetLineField |
| S19 | Set colour | data-changing | LineOp::SetLineField |
| S20 | Set thickness | data-changing | LineOp::SetLineField |
| S21 | Set line style (Solid, …) | data-changing | LineOp::SetLineField |
| S22 | Set default wait time | data-changing | LineOp::SetLineField |
| S23 | Toggle "sync routes" (return route mirrors forward) | data-changing | LineOp::SetLineField |
| S24 | Switch Forward/Return route being edited | view-only (editor UI) | limit: editor display state; route ops take the direction as a parameter |
| S25 | Toggle time display Δt / Σt | view-only (editor UI) | limit: editor display state; time ops take segment or cumulative times directly |
| S26 | Empty route: pick first stop | view-only (form state) | limit: form step; LineOp::CreateRouteBetween takes both stops |
| S27 | Empty route: pick second stop → build initial route | data-changing (lines) | LineOp::CreateRouteBetween |
| S28 | Empty route: clear first-stop pick | view-only | limit: form step; LineOp::CreateRouteBetween takes both stops |
| S29 | Extend route: add station at start | data-changing | LineOp::ExtendRoute |
| S30 | Extend route: add station at end | data-changing | LineOp::ExtendRoute |
| S31 | Remove first or last stop | data-changing | LineOp::RemoveEndStop |
| S32 | Set segment travel time (Δt mode) | data-changing | LineOp::SetSegmentDuration |
| S33 | Set cumulative time at stop (Σt mode) | data-changing | LineOp::SetCumulativeTime |
| S34 | Set wait time at stop (incl. first stop) | data-changing | LineOp::SetWaitTime |
| S35 | Choose track on segment (when >1) | data-changing | LineOp::SetTrack |
| S36 | Choose platform (origin / destination / both) | data-changing | LineOp::SetPlatform |
| S37 | Toggle turnaround at route end (forward or return) | data-changing | LineOp::SetLineField |
| S38 | Schedule mode Auto / Manual | data-changing | ScheduleOp::SetScheduleMode |
| S39 | Auto: train number format | data-changing | ScheduleOp::SetAutoSchedule |
| S40 | Auto: days of week (per day / "all") | data-changing | ScheduleOp::SetAutoSchedule |
| S41 | Auto: frequency | data-changing | ScheduleOp::SetAutoSchedule |
| S42 | Auto: first departure (forward) | data-changing | ScheduleOp::SetAutoSchedule |
| S43 | Auto: toggle sync departure offsets | data-changing | ScheduleOp::SetAutoSchedule |
| S44 | Auto: return first departure | data-changing | ScheduleOp::SetAutoSchedule |
| S45 | Auto: last departure | data-changing | ScheduleOp::SetAutoSchedule |
| S46 | Auto: return last departure | data-changing | ScheduleOp::SetAutoSchedule |
| S47 | Manual: add departure (from the forward route's first station to its last in travel order, all days; returns `departure:<uuid>`) | data-changing | ScheduleOp::AddManualDeparture |
| S48 | Manual: edit departure time | data-changing | ScheduleOp::UpdateManualDeparture |
| S49 | Manual: from station | data-changing | ScheduleOp::UpdateManualDeparture |
| S50 | Manual: to station | data-changing | ScheduleOp::UpdateManualDeparture |
| S51 | Manual: days of week | data-changing | ScheduleOp::UpdateManualDeparture |
| S52 | Manual: train number | data-changing | ScheduleOp::UpdateManualDeparture |
| S53 | Manual: repeat interval | data-changing | ScheduleOp::UpdateManualDeparture |
| S54 | Manual: repeat until | data-changing | ScheduleOp::UpdateManualDeparture |
| S55 | Manual: remove departure | data-changing (destructive in part) | ScheduleOp::RemoveManualDeparture |
| M1 | Open import file picker (button / `import_data` Cmd/Ctrl+Shift+O) | view-only | limit: file picker; the agent passes a path under an owner-listed file root to the ImportOp |
| M2 | Import JTrainGraph `.fpl`. Immediate, no dialog | data-changing (graph + lines) | ImportOp::ImportJTrainGraph |
| M3 | Import NIMBY `.json` → open "Import NIMBY Rails Schedules" window | view-only | limit: parse step that opens the selector; ImportOp::ImportNimby parses the file itself |
| M4 | NIMBY: Create infrastructure vs Use existing | form | limit: form field; a parameter of ImportOp::ImportNimby |
| M5 | NIMBY: "update existing lines" (only shown with Use existing) | form | limit: form field; a parameter of ImportOp::ImportNimby |
| M6 | NIMBY: select all lines | form | limit: form field; a parameter of ImportOp::ImportNimby |
| M7 | NIMBY: select none | form | limit: form field; a parameter of ImportOp::ImportNimby |
| M8 | NIMBY: toggle one line | form | limit: form field; a parameter of ImportOp::ImportNimby |
| M9 | NIMBY: Import (disabled until ≥1 line selected) | data-changing (graph + lines) | ImportOp::ImportNimby |
| M10 | NIMBY: Cancel | view-only | limit: cancels a form; no state change |
| M11 | Import CSV (any other extension) → open "CSV Column Mapping" window | view-only | tool:analyze_csv |
| M12 | CSV: pattern repeat (grouped multi-line format) | form | limit: form field; a parameter of ImportOp::ImportCsv |
| M13 | CSV: "use existing infrastructure only" | form | limit: form field; a parameter of ImportOp::ImportCsv |
| M14 | CSV: set column type (Station Name, Platform, Track Distance, Distance Offset, Track Number, Arrival, Departure, Travel Time, Wait Time, Offset, Skip; `csv.rs:8-20`) | form | limit: form field; a parameter of ImportOp::ImportCsv |
| M15 | CSV: per-group line name | form | limit: form field; a parameter of ImportOp::ImportCsv |
| M16 | CSV: per-line default wait time | form | limit: form field; a parameter of ImportOp::ImportCsv |
| M17 | CSV: Import (validates ≥1 Station Name column) | data-changing (graph + lines) | ImportOp::ImportCsv |
| M18 | CSV: Cancel | view-only | limit: cancels a form; no state change |
| P1 | Open Settings window (button / `open_settings` Ctrl+,) | view-only | UiAction::OpenSettings |
| P2 | Track handedness Right/Left | data-changing (settings), live | SettingsOp::SetTrackHandedness |
| P3 | Default node distance (1-20 grid squares) | data-changing (settings), live | SettingsOp::SetDefaultNodeDistance |
| P4 | Minimum separation (conflicts) | data-changing (settings), live | SettingsOp::SetMinimumSeparation |
| P5 | Station crossing margin (conflicts) | data-changing (settings), live | SettingsOp::SetStationMargin |
| P6 | Ignore same-direction platform conflicts | data-changing (settings), live | SettingsOp::SetIgnoreSameDirectionPlatformConflicts |
| P7 | Open Display Options popover (graph view) | view-only | UiAction::OpenDisplayOptions |
| P8 | Legend: show conflict markers | data-changing (legend) | LegendOp::SetShowConflicts |
| P9 | Legend: block occupancy on hover | data-changing (legend) | LegendOp::SetShowLineBlocks |
| P10 | Legend: distance-based spacing | data-changing (legend) | LegendOp::SetSpacingMode |
| P11 | Rebind a shortcut (click, then press keys. Conflicts and the new-window key Cmd/Ctrl+Shift+N are rejected, and browser-conflict risk is warned) | app/window (user settings) | UiAction::SetShortcut |
| P12 | Clear a shortcut | app/window | UiAction::ClearShortcut |
| P13 | Reset a shortcut to default | app/window | UiAction::ResetShortcut |
| P14 | Reset all shortcuts | app/window | UiAction::ResetAllShortcuts |
| P15 | Check for updates on launch | app/window | limit: owner-only setting; the agent cannot turn update checks on or off |
| P16 | Send automatic crash reports (takes effect next launch) | app/window | limit: owner-only setting; the agent cannot turn crash reporting on or off |
| V1 | Switch tab (click) | view-only | UiAction::SwitchTab |
| V2 | Switch tab by digit 1-0 (no modifiers; indexes `views` order, not the window's tab strip) | view-only | UiAction::SwitchTab |
| V3 | Add a tab for an existing view / infrastructure ("+" select) | view-only (window layout) | UiAction::AddTab |
| V4 | Close tab (the view itself is kept) | view-only (window layout) | UiAction::CloseTab |
| V5 | Reorder tabs by drag within a window | view-only (window layout) | UiAction::ReorderTabs |
| V6 | Rename view (double-click tab, Enter/blur commits, Esc cancels) | data-changing (views) | ViewOp::RenameView |
| V7 | Toggle Create View mode (`create_view` Cmd/Ctrl+Shift+V) | view-only | UiAction::SetEditMode |
| V8 | Add view waypoint (click node on canvas, or dropdown) | view-only (form) | UiAction::AddViewWaypoint |
| V9 | Remove view waypoint | view-only (form) | UiAction::RemoveViewWaypoint |
| V10 | Create view from waypoints (name + Create) | data-changing (views) | ViewOp::CreateViewFromWaypoints |
| V11 | Open line in a new view ("Open in View") | data-changing (views) | ViewOp::OpenLineInView |
| V12 | Pan: hold Space and drag, or WASD | view-only | UiAction::Pan |
| V13 | Zoom: mouse wheel or `=`/`-` | view-only | UiAction::Zoom |
| V14 | Horizontal time scale `]`/`[` (graph views); wheel over time header | view-only | UiAction::SetTimeScale |
| V15 | Reset view `R`: the infrastructure view fits the whole network (zoom down to 0.01), the graph view goes to zoom 1 | view-only | UiAction::ResetView |
| V16 | Filter by day (All / Mon…Sun). Also filters journeys and conflicts | view-only | UiAction::SetDayFilter |
| V17 | Scrub visualisation time (click/drag on graph) | view-only | UiAction::SetVisualizationTime |
| V18 | Resize station label column (graph view) | view-only (persisted via viewport) | UiAction::SetStationLabelWidth |
| V19 | Resize sidebar | view-only (persisted via viewport) | UiAction::SetSidebarWidth |
| V20 | Toggle sidebar | view-only | UiAction::ToggleSidebar |
| V21 | Infrastructure "Show Lines" toggle (only if localStorage `enable_line_view` is set) | view-only | UiAction::SetShowLines |
| V22 | Line mode: hide unscheduled | view-only | UiAction::SetHideUnscheduled |
| V23 | Line mode: line gap width | view-only | UiAction::SetLineGapWidth |
| V24 | Hover tooltips (conflict, station label, journey block highlight) | view-only (passive) | limit: passive hover; the read tools return the same data |
| V25 | (automatic) Regenerate "Main Line" view (it keeps its stations while the path between them is as long as the graph's longest shortest path, and takes that path otherwise) and the edge paths of station-range views when the graph's nodes or edges change. Line-sourced views follow their line | data-changing (views) | hook:view_regeneration |
| C1 | Open conflict list popover | view-only | UiAction::OpenConflictList |
| C2 | Click a conflict to zoom (×8) and pan the graph to it | view-only | UiAction::GoToConflict |
| C3 | Scroll to load more conflicts (pages) | view-only | UiAction::LoadMoreConflicts |
| C4 | (automatic) Detect conflicts after changes to lines, settings, day filter or active tab (300 ms debounce; visible lines only; view edge filter) | none (computed) | tool:get_conflicts |
| U1 | Undo (`undo`: Cmd+Z on mac, Ctrl+Z elsewhere; shows "Undoing last change" / "Nothing to undo" toast) | data-changing (graph + lines only) | tool:undo |
| U2 | Redo (`redo`: Cmd+Shift+Z on mac, Ctrl+Y elsewhere) | data-changing (graph + lines only) | tool:redo |
| U3 | Edit menu Undo/Redo (predefined native items) | app/window | limit: native Edit menu items act on focused text fields, not on project undo |
| A1 | New main window (Cmd/Ctrl+Shift+N, hard-coded) | app/window | UiAction::NewWindow |
| A2 | Tear a view tab off into a new window (drag outside, >1 tab) | app/window | UiAction::MoveTabToWindow |
| A3 | Drag a tab into another RailGraph window | app/window | UiAction::MoveTabToWindow |
| A4 | (automatic) Restore secondary windows from saved layouts on launch | app/window | limit: automatic on launch; no user action |
| A5 | Check for Updates… (menu) | app/window | UiAction::CheckForUpdates |
| A6 | (automatic) Update check on startup (gated by P15) | app/window | limit: automatic on launch; no user action |
| A7 | Report issue (opens GitHub issues URL) | app/window | UiAction::ReportIssue |
| A8 | Accept alpha disclaimer (first run) | app/window | limit: first-run alpha disclaimer; the owner accepts it once |
| A9 | Close changelog popup (auto-opens after a version change) | app/window | limit: changelog popup after an update; the owner closes it |
| A10 | Menu: About, Services, Hide, Hide Others, Show All, Quit | app/window | limit: OS-standard menu item |
| A11 | Menu: Window → Minimize, Close Window | app/window | limit: OS-standard menu item |
| A12 | Menu: Edit → Cut/Copy/Paste/Select All | app/window | limit: OS-standard text editing |
| A13 | Second app launch focuses the existing main window | app/window | limit: OS single-instance handling |
| P17 | Agent API toggle (Settings > Application, or the "Agent API" menu checkbox) | app/window | limit: owner-only access control; the agent cannot change its own access |
| P18 | Agent API port | app/window | limit: owner-only access control; the agent cannot change its own access |
| P19 | Copy the `claude mcp add` command | app/window | limit: owner-only access control; the command carries the token |
| P20 | Agent file roots (add or remove a folder) | app/window | limit: owner-only access control; the roots bound the agent's file access |
| P21 | Minimum headway (conflicts) | data-changing (settings), live | SettingsOp::SetMinimumHeadway |
| P22 | Junction clearance (conflicts) | data-changing (settings), live | SettingsOp::SetJunctionClearance |
| P23 | Regenerate the agent API token (the old token stops working at once, also on a running server; the copied command then carries the new one) | app/window | limit: owner-only access control; the agent cannot change its own access |
| P24 | Check platform length (conflicts; on for new projects, off after a NIMBY infrastructure import) | data-changing (settings), live | SettingsOp::SetCheckPlatformLength |
| P25 | Minimum path signal wait (conflicts; shortest `path_blocked` wait reported, 20 s by default) | data-changing (settings), live | SettingsOp::SetMinimumPathWait |
