# Solidweave: project overview

Goal: a parametric 3D CAD system in Rust, built around a Grasshopper-style node
graph that an AI can read and edit, with NVIDIA's OpenUSD B-rep format as the
exchange format.

## File layout

The repository is a normal Cargo workspace (`cad_app/`, `mini_brep/`,
`node_graph/`, `usd_brep/`); run `cargo test --workspace` at the root.

## The crates

```
cad_app ──► node_graph ──► mini_brep ◄── usd_brep
(egui UI)   (visual        (B-rep        (NVIDIA BrepArray I/O;
            program)        kernel)       converts mini_brep solids)
                │                            ▲
                └────── exports through ─────┘
```

Only `cad_app` has external dependencies (eframe/egui 0.36, egui-snarl 0.12,
rfd 0.17 for file dialogs, ureq 3 and serde_json 1 for the AI assistant, png
and base64 for its pictures). Sizes (src, with tests): mini_brep ~11,000 lines,
node_graph ~6,300, usd_brep ~4,700, cad_app ~6,400.

### cad_app (egui 0.36 / eframe, egui-snarl 0.12, rfd 0.17, ureq 3, serde_json 1)
The desktop editor: `cargo run -p cad_app`.
- Menu bar: File (New, Open, Save, Save As, Export `.usda` / `.stl`,
  Examples), Edit (Undo, Redo), View (Fit, Arrange nodes). Shortcuts Ctrl+N/O/S,
  Ctrl+Shift+S, Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z, Ctrl+F. The title shows the
  file and a `*` when modified; New/Open/Examples ask before discarding.
- Files (`.swv`) are the graph's text form with each node's canvas position
  as a `# @ x,y` comment: plain text an AI can read and write.
- Undo/redo keep snapshots of that text and rebuild the graph with
  `Graph::from_text`; one pointer gesture (a whole slider drag) is one step.
- Node canvas (egui-snarl) on the left. The `Graph` is the single source of
  truth: every canvas gesture calls the command API, and an edit the graph
  rejects (type mismatch, cycle) never appears; its reason shows in the
  status bar. Sliders edit through `set_number`; right-click adds, names or
  removes nodes from the registry (`node_graph::create`). A named node's title
  shows the name, then its type. Nodes without a saved position (`arrange` in
  `editor.rs`) go just left of what they feed, and tall columns wrap, so a
  graph of hundreds of nodes fits the view; View → Arrange nodes does this
  afresh for the whole graph, and Undo reverts it.
- Speed: an edit recomputes only the nodes that depend on it, on another
  thread (`background.rs`), so a slow part does not stop the window. A job
  evaluates a clone of the graph and makes the preview's triangles. The graph
  then adopts the results, except for nodes edited meanwhile: every edit
  stamps the nodes it reaches, and only equal stamps count. The old preview
  stays until the new one is there; during a long drag each finished job is
  shown, and on release an outdated one is stopped before its next node. A
  frame waits up to 8 ms for a job it starts, so small parts change in the
  same frame. An export waits for the part. If the kernel panics, the status
  bar says so and the next edit tries again. Measured on the surfboard
  without a window or GPU, on a busy machine: while its thickness is dragged
  (about 1 s or more per recompute) the median frame takes 29 ms and the
  worst 63 ms. The dev profile is optimised, as an
  unoptimised egui is too slow for hundreds of nodes.
- 3D preview in the middle: the graph's results only (solids no other
  geometry node consumes, so a boolean's cutter is not drawn over its
  result), plus the selected nodes' solids in blue. Orbit camera,
  back-face culling and flat shading on the CPU, drawn on the GPU through
  a wgpu paint callback with a depth buffer and 4x MSAA (falls back to
  egui's painter and the painter's algorithm without wgpu). Export writes
  the same results. A node's right-click menu shows or hides its solids in
  the preview, whatever the rule above says. The choice lasts for the
  session; it is not saved.
- The canvas is fitted to the graph when a file opens. Closing the window
  with unsaved changes asks first.
- The text form (what the AI reads) and status at the bottom.
- AI assistant on the right (`ai.rs`), hidden until View → AI assistant;
  it needs `ANTHROPIC_API_KEY` set
  (model `claude-opus-5-5`, or `SOLIDWEAVE_MODEL`). Claude gets the node
  catalog (`node_graph::catalog`), the graph's text form and its check
  report, and tools that map one to one onto `node_graph::Command`, plus
  `write_graph` (through `Graph::from_text`), `check`, `patch` (several
  commands or none) and `inspect` (what one node outputs: numbers, points,
  each solid's size, volume, separate pieces and hollows), `check_fit` and
  `render` (both below). Refused commands
  go back to it as tool errors that say what would work. When it stops,
  `Graph::check` runs; if there are problems they go back to it, up to 3
  times. At most 25 requests per prompt. The whole turn is one undo step.
  Requests run on a background thread, and so do its tools, on copies of
  the graph and the conversation; if the user edits the graph meanwhile, that
  step is done again on theirs. Nodes it adds are laid out below the
  existing ones. The conversation logic is tested with recorded replies;
  `cargo test -p cad_app -- --ignored` runs one live session. A reply that
  was cut off or declined ends the turn with an error and runs none of its
  tool calls.
- Pictures (`render.rs`): the `render` tool draws the solids in software, so
  the MCP server needs no window or graphics card: parallel projection, depth
  buffer, 2x2 samples per pixel, a colour per node and dark edge lines, 1000 x
  700 PNG. Nine named views; `nodes`, `hide` and `focus` choose what is drawn;
  `section` (`y=0`) removes the viewer's side of a plane. A line of sight that
  leaves a solid more often than it enters it began inside, which is where the
  hatched cut face goes; this also holds where two parts fit exactly. The
  surfboard takes 0.4 to 1 s in a release build.
- Measuring the assistant (`prompts.rs`, `measure.rs`, `bin/measure_ai.rs`):
  29 prompts, 24 for new parts and 5 that change one, each with a reference
  graph. The references' volumes agree with ones worked out by hand to 1e-8
  (the two pipe tees, by counting points, to 2e-3). A part is compared by
  volume (0.1%), outside size (0.02 mm), pieces, hollows, and its centre of
  mass and spread of material, which show a feature in the wrong place; it may
  be moved, turned a quarter turn or mirrored. Tests change every number in
  every reference by about 5%: all that matter are noticed but one, a cross
  hole tilted by 4.5 degrees. Scores are given for "valid" (`Graph::check` is
  clean) and "right" (also matches), at the first finish and after the fix
  rounds. Runs that got no answer (network, key, busy service) are not
  counted. Not run against the API yet.
- MCP server `solidweave-mcp` (`mcp.rs`, JSON-RPC over stdio, registered in
  `.mcp.json`): the same tools for an outside AI client such as Claude Code,
  plus `open`, `restore`, `guide` and `export`. Every edit is saved to the
  open `.swv` file. The editor watches its open file and reloads it when it
  changes on disk (one undo step; if there are unsaved edits it only warns),
  and the server reads back edits the editor saved, so a person and an AI
  can work on the same part.
- What the AI reads back (`node_graph/src/changes.rs`, `ai.rs`, `mcp.rs`):
  `check` judges the graph as it is, so it called a surfboard without its
  hull sound: the steps before the hull had become results. Each edit's reply
  therefore says which results are gone, new or of another size, and `check`
  notes results without a name when others have one. `check` leaves out the
  graph's text, which `get_graph` gives (5,000 characters instead of 19,700
  on the surfboard), but tells what the user changed. The price is that a
  single edit now evaluates the graph (about 1 s for a surfboard slider;
  the `check` after it is then quick). The server's
  instructions are short because Claude Code cut the former ones at about
  4,050 characters, in the middle of the node list; that list is in `guide`.
- Revisions (`revision.rs`): the editor and the server share only the file,
  so a revision is a hash of the graph (nodes, settings, wires; not canvas
  positions), not a counter. Every MCP edit has a base: `base_revision`, or
  the last revision the client was shown. If the user saved a change since,
  the edit is refused with `CONFLICT_STALE_REVISION` and a node-by-node diff.
  `idempotency_key` makes a retry safe; `check` and `get_graph` can read any
  of the last 64 revisions, and `restore` puts one back with its layout, as
  an edit of its own; `patch` applies several commands or none. Files are
  written to a temporary file and renamed, so neither side reads a
  half-written one.
- Autosave (`app.rs`, on by default, File → Autosave): edits to an open file
  are saved when the pointer gesture or assistant turn that made them ends,
  so the server sees them. If the file holds something the editor has not
  read, autosave stops and the user chooses: save to keep their version, or
  reopen. Moving nodes alone is not saved until the next edit or save.
  Limit: on either side, a save by the other landing between the last
  comparison and the write can still be lost.
- Examples (`document.rs`, written as graph text and tested): machined
  block (booleans; the start-up document), drilled plate (holes), turned
  parts (revolve, torus, sphere), pipe tee (crossing pipes).
- Not checked by hand yet: file dialogs, shortcuts, live undo coalescing,
  selection highlight, autosave, preview toggles, canvas fit and the closing
  prompt are covered by unit tests of their logic only.

### mini_brep
A small B-rep kernel (`lib.rs`, `boolean.rs`, `curved.rs`, `trim.rs`, `traced.rs`, `shells.rs`,
  `ring.rs`, `local.rs`, `round.rs`, `shell.rs`, `along.rs`).
- Geometry: `Vec3`, `Curve` (below),
  `Surface::{Plane, Cylinder, Cone, Sphere, Torus}`, with the BrepArray
  schema's own parameterisations. All but the plane are surfaces of
  revolution, S = origin + ρ(v)·r̂(u) + h(v)·axis; `Surface::profile(v)` gives
  ρ, ρ′, h, h′, and one code path serves them all. Normals point away from the
  axis (torus: from the tube's centre line).
- `Face::uv_rect`: a face that is its surface's whole (u, v) rectangle (full
  turns, spheres, tori). Its loops only list its edges, since a sphere's
  poles leave the loop open in (u, v); it is exported `rectangular`, as SMLib
  does.
- Topology: Vertex → Edge → CoEdge → Loop → Face → Shell, stored in flat arenas
  with typed ids. No `Rc<RefCell>`. `Face::sense` says whether the surface
  normal points out of the solid (false for a round hole's wall).
- A CoEdge is a face's directional use of an edge. In a closed solid, every edge
  is used once forward and once reversed. A full circle is one closed edge
  (start vertex = end vertex); a cylinder face is closed by a seam edge it uses
  twice, as in NVIDIA's SMLib output.
- `Profile { outer: Ring, holes: Vec<Ring> }`, a `Ring` being a polygon, a
  circle or a `Path` of straight sides and arcs. Each `Corner` of a path has a
  `bulge` for the side after it, tan(angle turned / 4), as in DXF: 0 is
  straight, ±1 a half circle. An arc extrudes to a part of a cylinder and
  revolves to a part of a sphere or torus. `Profile::validate()` (`ring.rs`) checks flatness, simple rings, holes strictly
  inside the outline and apart (touching counts as overlap), since a misplaced
  hole still gives valid topology.
- Builders: `extrude(&Profile, h)`; `make_box`, `make_cylinder`,
  `extrude_polygon`, `extrude_profile` build on it. `revolve(&[[r, z]])` spins
  a polygon round Z into discs/rings, cylinders and cones (tips on the axis
  allowed; `check_revolve_profile` rejects crossing the axis, pinches and
  enclosed hollows). `revolve_path(&[Corner])` spins an outline with arcs too:
  an arc whose centre is on the axis sweeps a part of a sphere, any other a
  part of a torus. A torus's major radius may be zero or negative: the arc's
  centre then lies on or beyond the axis, as for the side of a barrel, and only
  the part with ρ > 0 is the surface. An arc that ends on the axis square to it
  (meant to about three digits, then taken as exact) makes a smooth dome; at a
  slant it makes a pointed or dented tip, as of a bullet or an apple. `revolve_part`, `revolve_path_part` and `make_torus_part` stop short of a
  full turn and close the ends with flat faces. `make_sphere` and `make_torus` copy SMLib's topology
  (sphere: 2 poles, 1 half-circle seam; torus: 1 vertex, 2 closed seams).
  Cones always point their axis to the wide end, keeping semiAngle in
  (0, π/2): NVIDIA's validator demands that (BA_515) though its schema
  allows (−π/2, π/2). Low level: `add_vertex`, `add_edge`,
  `add_face`, `add_shell`.
- Reworking finished solids. A `Pick` (`local.rs`) says which edges or faces are
  meant by where they are (a side, a direction, nearest to a point), never by
  number. `rounded` and `bevelled` (`round.rs`) ease straight edges whose faces
  run along them, and circles whose faces share their axis; edges that run on
  smoothly go along. At a corner of three edges, one, two (a mitre) or all
  three (a ball) may be eased. Other edges are refused with the place.
  `hollowed` (`shell.rs`) moves every face inwards by the wall and cuts out what
  is inside; a wall as thick as a rounding is refused, so hollow first and
  round after. `stamped` presses shapes into the surface or raises them, the
  bottom following the surface.
- Carrying a profile along (`along.rs`): `sweep` follows straight stretches and
  circular bends without twisting (open routes only, every corner with a
  radius); `loft` joins outlines at rising heights, exactly for circles above
  each other and by flat facets of 5° otherwise, without holes; `thread` makes
  an ISO metric rod of flat facets, 24 to a turn, without a lead-in.
- `pieces()` (`shells.rs`) groups shells into separate solids, each an outer
  shell with its hollows, by solid-angle containment; `piece_counts()` says
  how many there are.
- `face_uv_loops()` gives each face's trim loops in (u, v) ("pcurves"); angles
  jump a full turn across a seam so loops close. Planar and trimmed faces use
  it for mass properties, tessellation and UV trim curves; `uv_rect` faces use
  their rectangle instead.
- `validate()` checks closed loops, edges on their face's surface (sampled)
  and inside its `uv_rect` (`OutsideRect`: SMLib found part-turn cones
  covering the mirrored side, which the volume tests could not see),
  vertices on their edge's curve, edge use (twice, opposite directions) and
  Euler–Poincaré per shell, V − E + F − H = 2 − 2·genus (even and ≤ 2).
  `genus()` / `shell_genus()` report it. Euler cannot tell a real through-hole
  from a defect with the same counts.
- `volume()` and `surface_area()`: divergence theorem. Planes via Green's
  theorem round their (u, v) loops; surfaces of revolution in closed form in
  u and 8-point Gauss–Legendre in v: exact for cylinders and cones, to
  rounding for spheres and tori. `bounding_box()` is exact (reaches a
  sphere's equator, on no edge). `tessellate()` ear-clips planar faces and
  grids curved ones at 64 segments per turn; `to_stl()`.
- `Curve::{Line, Circle, Ellipse, Traced}`. A traced curve (`traced.rs`) is
  where two surfaces cross: points a few degrees apart, and between them
  Newton's method on the two surfaces, so every point on it is exact to
  rounding. `Curve::cubic` fits a smooth cubic to it for export.
- `rotated(center, axis, angle)` and `translated(d)` carry a whole solid along.
- Booleans: `a.boolean(&b, BooleanOp::{Union, Difference, Intersection})`.
  Two methods, chosen by the faces.
- Flat faces only (`boolean.rs`): faces are cut into convex
  polygons and clipped against BSP trees (csg.js's algorithm, reimplemented),
  which resolves coplanar faces; the soup is rebuilt into a B-rep (weld,
  close T-junctions, merge each plane's pieces into faces with holes, drop
  vertices mid-edge, group shells) and validated. Results may be empty or
  have several shells (pieces, inner hollows). Non-manifold results (solids
  touching along an edge) are reported as errors. If the pieces do not join,
  the method below is tried. Welding and T-junction search are O(n²): fine for
  parts, slow for meshes.
- Any curved face (`curved.rs`, `trim.rs`, `traced.rs`): each pair of faces is
  intersected (lines, circles and ellipses in closed form, other curves
  traced), each face is cut along the curves found, each piece is classified
  by ray casting, and the kept pieces are merged and sewn. A curved face may
  have any outline and holes; its loops close in (u, v) through seam edges.
  It covers holes at any angle, crossing pipes, ball corners, cut cones and
  rings. Refused, with a reason: faces that touch or very nearly do, and
  results with no thickness somewhere (solids that only touch along a line or
  at a point of a face). Two solids that touch only corner to corner give two
  shells.
- Speed: each face has a bounding box (`Extent`), so faces that cannot meet
  are not intersected and faces clear of the other solid are not classified;
  the rest, and mass properties, are spread over the cores (`parallel.rs`,
  scoped threads, results in input order).
- Integrals along traced edges (`trim::integral`) halve each stretch until it
  settles to rounding, or until the error is tiny and stops falling. The second
  rule matters where surfaces part at a very small angle: points there are
  uncertain by more than a rounding, and halving would never settle.
- Trimmed faces: the side of the nearest edge decides what is inside
  (`trim::place_among`). Seams are placed where no face winds round by more
  than a turn where that is possible, as BrepArray has no range for one.

### node_graph
A Grasshopper-style dataflow engine on top of mini_brep (and usd_brep, for
export).
- Every port carries a list. Nodes define `solve` for one item, and the engine
  applies longest-list matching. List nodes override `solve_lists`.
- Nodes: Slider, Series, MassAdd, Rectangle, Polygon, Circle, Outline, Move,
  Difference, Extrude, Revolve, Sphere, Rotate, MoveSolid, SolidUnion,
  SolidDifference, SolidIntersection, Volume, UsdExport; LinearPattern,
  CircularPattern, Mirror, Fuse, CutAll (`pattern.rs`); Fillet, Chamfer, Shell,
  Engrave, Sweep, Loft, ProfileList, Thread, Text (`shape.rs`); MetricSize and
  BearingSize (`standard.rs`). Rotate turns a solid
  round the origin (X, then Y, then Z, in degrees) and MoveSolid places it,
  for slanted holes and crossing pipes. Revolve spins a profile drawn in XY
  (x = distance from the axis, y = height) round Z, arcs and rounded corners of an Outline included (domes,
  knobs, barrels, bottles); a circle clear of the axis gives a torus; its `angle` input is in degrees, 360 by default. Solid
  booleans may give several pieces, which `check` points out; only an empty
  result is refused. Profiles travel as
  `Value::Profile` (outline plus holes). `Difference` cuts the whole holes
  list out of each outline and validates the result, so a hole off the
  plate fails there, at the node that caused it.
- Geometry goes through a `Kernel` trait (`kernel.rs`). The graph owns one kernel
  (default `MiniBrep`) and passes it to every solve. Solids on wires are opaque
  `Rc<dyn Solid>` and can measure themselves and export themselves as a
  BrepArray, which is the kernel-neutral exchange form.
- `UsdExport` turns all its input solids into one `.usda` layer, with one
  BrepArray prim per solid, and validates it after reading it back. It returns
  text; the caller writes the file.
- Edits go only through `add_node`, `connect`, `disconnect`, `set_number`,
  `set_state`, `set_label`, `remove_node` and `set_kernel`. These are also the AI's tool calls.
- `connect` rejects type mismatches and cycles. Errors stay local to the node
  that failed, and downstream nodes get empty data.
- Evaluation is incremental: only dirty nodes and their dependents recompute.
- `to_text()` produces the compact form an LLM reads, for example
  `n6 = Extrude(profile=n4.P, height=n5.S)`, and `Graph::from_text()`
  (`text.rs`) reads it back with node ids kept, lines in any order and
  `#` comments ignored. Wires go through `connect`, so mismatches and cycles
  are refused; errors name the line. Constants other than an input's
  default are refused: numbers come from Sliders, so they stay editable.
- `Outline` draws a profile point by point (`path.rs`):
  `path=[(0, 0), (n0.N, 0, 5), (n0.N, 20), arc(n0.N / 2, 28), (0, 20)]`.
  `(x, y)` is a corner, `(x, y, r)` one rounded with radius r, and `arc(x, y)`
  bends the side between its neighbours through that point. Every number can be
  a formula; as with formulas, each output read is also a wire into the one
  input. Only a corner between two straight sides can be rounded. Removing a
  node the path reads puts the whole path back to its default. Versions before
  2026-12-16 cannot read a file with an Outline.
  `smooth(x, y)` is a point a smooth curve goes through. The curve is made of
  arcs, two from point to point, that run into each other without a kink, so
  its solids stay exact.
- Picks and routes (`pick.rs`) are written the same way:
  `edges=[top & outer, near(10, 0, 5)]` for Fillet, Chamfer and Shell, and
  `route=[(0, 0, 0), (40, 0, 0, 8), (40, 30, 0)]` for Sweep.
- Text (`letters.rs`) reads the outlines of the typeface Hack from
  `node_graph/fonts/` (MIT and Bitstream Vera licence, kept beside it), which is
  built into the program. Its curves become short straight sides.
- Reusable parts (`part.rs`): `part Boss "what it is"` … `end` before the nodes
  holds a graph of its own. Its named Sliders are the inputs of nodes of type
  `Boss`, and what it makes is their output. `library.txt` holds ten that are
  always there: screws, nut, washer, bearing, and the holes and bosses they
  need. Their sizes were written from memory of the ISO standards and have not
  been checked against them.
- Goals (`goal.rs`, the AI's `find_slider`): finds the value of a Slider for
  which an output, such as a volume, reaches a target.
- Versions before 2026-12-16 cannot read a file that uses any of these.
- A number input takes a wire, a constant (`y=90`) or a formula
  (`x=n0.N / 2 - 5`; `formula.rs`, `set_input`): `+ - * /`, brackets, `pi` and 13
  functions, angles in degrees. Each output a formula reads is also a wire, so
  several wires can lead into one input, and the cycle check, recomputing and
  the canvas need nothing special. Formulas work item by item on lists. Removing
  a node a formula reads, or one of its wires, gives the input its default
  back. Versions before 2026-12-15 cannot read a file with constants.
- `Graph::check_fit` (`fit.rs`): intersects every two result solids whose boxes
  meet, then does so again, with `check`, for each slider at either end of its
  range, one at a time. It reports only what is new there: problems,
  overlaps, and changes in the number of pieces or hollows. Parts that touch do
  not overlap; where the kernel refuses a pair that nearly touches, the report
  says it could not tell. Each trial is a copy of the graph that shares what
  the slider does not move, so trials run side by side and unchanged parts are
  not validated again. Combinations of sliders are not tried. It stops after
  `max_seconds` and lists what it did not get to.
- Any node can have a name (`set_label`, the AI's `set_name` tool), written
  `n3 = Slider(name="plate thickness", value=6, range=1..20)` and shown in the
  check report. Wires use ids, so names need not be unique and renaming
  recomputes nothing. At most 60 characters, without `"` or `#`. Versions
  before 2026-12-15 cannot read a file with names.
- Missing: data trees (nested lists), several wires into one input.

### usd_brep
Pure-Rust support for NVIDIA's `BrepArray` prim
(github.com/NVIDIA-Omniverse/usd-brep, Apache-2.0, released 2026-10-08).
- `usda`: USDA text reader, plus writing helpers.
- `usdc`: reader and writer for USD's binary format (`usdc.rs`, `usdc/`),
  checked by exchanging files with OpenUSD, as the format has no written
  specification we know of. Reads versions 0.4 to 0.12, writes 0.8.0.
  Matrices and other types BrepArray does not use are refused on writing.
- `model`: the full omniSolid schema as Rust types. One `attribute_table!`
  drives reading, writing and type checks.
- `validate`: modelled on NVIDIA's `brep_validator.py`, reimplemented in Rust,
  with the same `BA_xxx` codes and tolerances. The checks between arrays and
  geometry (BA_590, 591, 600–602, 610, 620, 660, 670, 680–682, 710, 720–722,
  750) are in `validate/consistency.rs`. Plus warnings `RS_001` (loop
  chaining) and `RS_002` (vertices on line, circle and NURBS edge curves).
- `convert`: `from_mini_brep` writes exact planes, cylinders, cones, spheres,
  tori, lines, circles and ellipses (conventions below); a torus whose tube
  reaches the axis or is centred beyond it (minor ≥ major) as an exact rational
  quadratic NURBS surface, since the schema wants a positive major radius
  (BA_521) and SMLib's level 2 check calls the first kind invalid (it compares
  the turn round the axis with limits meant for the turn round the tube); other crossing curves
  as cubic NURBS within 1e-8 of their size; and UV trim curves for trimmed
  faces (degree 1 for lines, rational quadratic for arcs, cubic for the rest).
  A face whose outline passes through a pole or a cone's tip has no UV curves,
  as they would leave a gap there (BA_763). Each separate
  piece becomes a Brep of its own, and each hollow a void region, as in
  NVIDIA's `cubeWithVoid.usda`.
- `to_mini_brep` imports one manifold solid, hollows included: exact planes,
  cylinders, cones, spheres and tori, trimmed in any way; ellipses; and NURBS
  that turn out to be flat faces, parts of tori, lines, circles, or edges where the two faces
  cross (which are traced again from the exact surfaces). It understands how SMLib writes shapes (circles as
  rational NURBS curves, cylinders as cones of angle 0, cones with a negative
  angle). Refused with a reason: other NURBS geometry, edges where two
  faces do not cross at a clear angle, and non-manifold models.

## Verified

Dated 2026-12-15 unless a row says otherwise. "Exports" are the 25 files
written by the usd_brep `demo` (flat, round, hollow and part-turn solids, and
curved booleans such as a slanted hole, a pipe tee, a drilled ball, a drilled
ring and a cone cut beside its axis) and the node_graph `graph_demo` (drilled
plate, 5-solid tower): 27 files, 32 solids. "Random solids" are three random
shapes (boxes, rods, balls, rings, cones) at random angles joined by two random
booleans, 400 files from each of three seeds. The exporter was corrected on the
first two seeds; the third was only used to check it. The program that wrote
them is not in the repository.

| Check | Result |
|---|---|
| NVIDIA's `.usda` files parsed (2026-10-13) | 137 / 137 |
| Exact read → write → read round trips, material bindings included (2026-12-15) | 131 / 131 (2 others are deliberately unreadable) |
| Same pass/fail verdict as NVIDIA's Python validator | 129 / 129 files of `TestFiles/`; 132 / 132 on 2026-10-13 |
| Defect each `Test_BA_xxx` file targets is reported | 107 / 107 |
| Files that each break one of the 17 rules between arrays and geometry (`broken_files.py`) | same verdict as NVIDIA's validator on 25 / 25 |
| `.usdc` files OpenUSD wrote, read by us (`usdc_exchange.py`, NVIDIA's files) | 155 / 155 in each of 8 versions, the same as the text files |
| `.usdc` files we wrote, read by OpenUSD | 154 / 155 the same; 1 refused (it holds a matrix) |
| NVIDIA's Python validator on our exports | 27 / 27 files pass |
| Exports loaded into NVIDIA's SMLib kernel (`smlib_import.py`) | 32 / 32 manifold solids |
| NVIDIA's `brep_geometry_validator.exe --level 2 --no-healer` (SMLib `AssertValid`) | 27 / 27 files, 0 invalid solids; it does fail NVIDIA's broken `coverage_limits` cylinders (7 checks each) |
| Outlines with arcs (2026-12-16): the demo's `ArcPlate`, and a lever from a graph with a slit and a cross hole cut through its arcs | manifold in SMLib, volumes within 3e-9; pass its level 2 checks and NVIDIA's Python validator. SMLib's areas differ by up to 2e-5; worked out by hand, ours agree to all 13 digits |
| Revolved arcs (2026-12-16): the demo's knob, barrel and dome, whole, as part turns and drilled, and 12 barrels of three curvatures cut by rods and planes | 19 / 19 manifold in SMLib, volumes within 4e-7; pass its level 2 checks and NVIDIA's Python validator. SMLib's areas differ by up to 1.6e-4; our volumes and areas match Pappus's rule and fine slicing in the tests |
| Finishing, sweeps, lofts, threads, pointed tips, smooth outlines, text and the part library (2026-12-16; `shapes_demo`, 28 parts, with the 33 of `demo`) | 61 / 61 files manifold in SMLib, and pass its level 2 checks and NVIDIA's Python validator; volumes within 4e-7. The 28 also go to OpenUSD and back as `.usdc` unchanged |
| Curved booleans again after the changes to pointed tips and to how faces are cut (2026-12-16, `CURVED_FIRST=7300000 CURVED_CASES=20000`) | none wrong; 39 / 39 against SMLib |
| Random solids loaded into SMLib | 1200 / 1200 files, volumes within 1.1e-5 (SMLib's integration error), apart from two solids smaller than 1e-5 that print with too few digits to compare |
| Random solids, SMLib's level 2 checks | 1198 / 1200 files; 400 / 400 on the third seed. The 2 others each have a sliver about 0.1 to 0.5 across, where SMLib finds gaps of 2 to 4 µm; in one it has only flat and spherical faces, exact to rounding |
| Random solids, NVIDIA's Python validator (third seed) | 350 / 400 files; see below for the 50 |
| Booleans vs SMLib's own booleans (`smlib_boolean.py`) | 39 / 39: 6 of boxes and 33 with curved faces, 17 of them slanted or crossing |
| Curved booleans on random solids, each result compared with its inputs at 40 random points (`CURVED_FIRST=200000 CURVED_CASES=40000 cargo test --release -p mini_brep random_results`) | 97,576 results, none wrong; 705 refused as touching or nearly so, 1,274 as having no thickness somewhere |
| NVIDIA's `Cube.usda` imported into mini_brep (2026-10-13) | V8 E12 F6, volume 1 |
| Solids built and exported by SMLib, imported by us (`smlib_export.py`, `import_files`) | 16 / 18 imported, volume and area within 1e-9 of exact; 2 refused (a part torus written as a NURBS surface, and two equal pipes' common part, where the pipes become tangent) |

Of the 50 random files the Python validator refuses, 48 are BA_365 ("edge NURBS
control vertex outside the extent") on prims with several Breps. All 48,692
control points in them lie inside their own Brep's extent: the script looks up
the NURBS curves' sizes by edge number (`_compute_nurbs_control_vertex_offsets`),
though the array has no entries for other edges, so it checks points against
the wrong Brep. The other 2 are BA_620: a small piece cut from a ring is far
from the ring's centre, which the format has to give as its origin. Our
validator reports those too, so `UsdExport` refuses such a solid.

NVIDIA's Python validator is structural: its own `coverage_limits` files with
broken cylinder seams pass it ("Seam validity needs the kernel"). SMLib does
check seams and closed edges, and accepts ours. SMLib's `area()` and
`volume()` are numerical: pass `relative_accuracy` (area defaults to 1e-3);
even then its area of its own cylinder is 1.2e-5 off, of its own sphere 2.9e-4,
and its volume of a 120° cylinder wedge 2.3e-6, so compare with exact values
where there is a formula.

To reproduce: `usd_brep/tools/compare_with_nvidia/run.sh <usd-brep checkout>`
compares validators (bash; needs `pip install usd-core
"usd-validation-nvidia>=1.22.0,<2"`). `smlib_import.py`, `smlib_boolean.py`
and `brep_geometry_validator.exe` need a built SMLib; see `CLAUDE.md`.

### The e-surfboard (`designs/`)

`e_surfboard.swv` is the largest part so far: 318 nodes (16 sliders), 33
solids in 26 named parts. It had 599 nodes before inputs could be constants;
`check` reports the same volume, area, box and counts for every solid.
`check_fit` is clean over all 32 slider ends: about 9 s in a release build on
8 cores, 84 s before 2026-12-15, when it ran out of its default 20 s. The
kernel's part (`curved.rs`) took it to 54 s, before trials ran side by side: curves where two surfaces cross
are dropped if they miss the box both faces are in, a face nothing crosses is
placed by a point of its edge, and an empty intersection needs no volumes.

The same graph always exports the same bytes, in debug and release builds
(`.usda`, `.usdc` and `.stl`; tried on this machine only), so design files can be
compared with git. The 599-node graph and this one export identical files. The
kernel must not let the order of a `HashMap` reach a result: sort, or use a
`BTreeMap`.

NVIDIA's Python validator and level 2 geometry checks find nothing
wrong and SMLib loads all 33 solids as manifold. It is a shape study: buoyancy,
strength, sealing and the jet's performance are not calculated.

Times on the development machine, `cargo run` build, with the 599 nodes: 1.2 s to build the whole
board, 0.9 to 1.1 s after a change to the hull's outline (nearly everything
depends on it), under 1 ms for the battery; 18 ms of interface code per frame
(median).

## Key facts about the BrepArray format

- **Radial edge model.** Region 0 of each Brep is the infinite void, and a
  simple solid is `[voidRegion, solidRegion]`. Each face has two faceuses, one
  per side. Edgeuses around an edge form a cycle through `nextRadialEUIndex`,
  so non-manifold models are allowed.
- **Packing.** Arrays are flat and indices are global. Each Brep owns a
  consecutive range of every array. Faces = faceuses / 2.
- **Geometry slots.** Geometry is packed per type in order of use: the k-th
  plane face uses plane k.
- **NURBS surface control points** are u major: `index = u * vCount + v`.
- **Export conventions**, from NVIDIA's OpenCASCADE importer and SMLib's own
  exports:
  - Surface normals follow the schema (curved surfaces: away from the axis).
    The void shell's faceuse is `same` when that normal points out of the
    solid, `opposite` when it points in (a round hole's wall).
  - Loops run counter-clockwise around the surface normal, holes clockwise.
  - An edgeuse with orientation `same` → `bottomEntry`; `opposite` → `topEntry`.
  - A full circle is one edge from a vertex back to itself. A closed surface
    is cut open by a seam edge its face uses twice.
  - A face covering its whole (u, v) rectangle (full turn, sphere, torus) is
    `rectangular`, with no UV curves.
  - A face that goes all the way round has its seam at u = 0 (turn
    `refDirection` to it), and a trimmed sphere face that does has the range
    from pole to pole. SMLib works out these faces' UV curves itself. With a
    seam or range of our own choosing it closed about 1 in 100 such files round
    the wrong side.
  - Cone semiAngle in (0, π/2): NVIDIA's validator requires it (BA_515)
    although the schema allows (−π/2, π/2).
- **Kernel size.** NVIDIA's repo is about 1M lines of C++, about 967k of which
  is the SMLib kernel. Porting it wholesale was rejected. The plan is:
  1. Port the data layer to Rust. Done: this is usd_brep.
  2. Call the kernel through FFI over its 12k-line `SM_API` C-style wrapper,
     behind a Rust `Kernel` trait. SMLib now builds here (Windows, VS 2022)
     and is driven from Python (`usd_brep` bindings) as a test oracle; FFI
     from Rust is not done.
  3. Later, reimplement modules one at a time. Not line by line: each module
     is designed from the start as idiomatic Rust, with the C++ used only as
     the specification and as a test oracle (same inputs, compare outputs).

## Design principles

- The AI edits the parametric graph or feature tree, never raw geometry.
- One command API serves the UI, scripts and the AI, so every AI action can be undone.
- A textual form of the model is the AI's native interface.
- A closed verification loop: propose → evaluate → validate → feed errors back.
- Show AI changes as reviewable diffs or ghost previews.
- Validity layers: Euler–Poincaré is necessary but not sufficient. It must be
  combined with edge-use, orientation, geometry-on-topology and
  self-intersection checks.

## Roadmap (next steps, roughly in order)

1. Done: a `UsdExport` node in node_graph that writes a graph's solids as BrepArray.
2. Done: a `Kernel` trait in node_graph so backends can be swapped (mini_brep now,
   SMLib through FFI later).
3. Done: mini_brep holes, genus in the Euler check, `Circle` and `Cylinder`;
   profiles with holes and circles in node_graph (`Kernel::extrude` takes a
   `Profile`); revolve, cones, spheres, tori; booleans of planar solids.
   Also done: export of several pieces and hollows, import of curved
   BrepArrays, revolving less than a full turn.
   Booleans with curved faces at any angle are done too, with ellipses,
   traced crossing curves and trimmed curved faces.
   Outlines with arcs and rounded corners are done, extruded and revolved.
   Pointed tips, smooth curves, fillets, chamfers, shells, sweeps, lofts,
   threads and text are done. Still to do: fillets where curved faces cross
   at a slant; closed sweeps; lofts with smooth sides and holes; faces that touch without crossing (now
   refused); finer triangles on long gentle arcs, in the preview and STL.
4. Done: `Graph::from_text`, so the AI can write whole definitions; it also
   powers save/load and undo.
5. Started: LLM tool calling over the graph command API, with a validation
   feedback loop, reusable parts, goals and a part library (`node_graph::command`, `cad_app/src/ai.rs`), and a fixed set
   of prompts with a scorer (`measure_ai`). `measure_ai --claude-code`
   measures Claude Code with the MCP tools instead, on a subscription (2026-12-16:
   `plate` and `washer` right, 1 run each). Still to do: run it with a key,
   record the rates here, and fix what the failures show.
6. Started: `cad_app` with a node canvas, 3D preview, menus, save/load,
   undo/redo, export, examples, autosave, preview toggles, a wgpu
   depth-buffered viewport, and computing off the interface thread. Still to
   do: try these by hand.
7. Done: the 17 validator rules between arrays and geometry.
8. Done: binary `.usdc` files, read and written without other libraries.
9. Done: material bindings, of a whole BrepArray and of subsets (which faces or
   Breps use which material), are read and written in both formats. The
   materials themselves are not written, only an empty `over` at each path, so
   layer the file with the one that defines them.
10. Planned (noted 2026-12-16, none started): make Solidweave faster and cheaper
    for an AI to drive. Measured on `measure_ai --claude-code plate`: the guide
    takes about 7,500 tokens, tool descriptions and Claude Code's own
    instructions about 9,300, and all that the AI wrote 471, in five tool calls.
    Measure the same prompts before and after each change. In the order to do them:
    1. A short guide: the key rules and one line per node, with a tool to look
       up a node's details. Guess: about 2,000 tokens.
    2. One `build` call that opens the file, writes the part, checks it and
       returns its measurements, with a small picture only if asked.
    3. Facts in place of pictures: holes with their size and place, the
       thinnest wall, and so on.
    4. Bigger building blocks, such as `Enclosure` and `PlateWithHoles`, one line
       in place of 5 to 15 nodes.
    5. Errors that say what would work: "the largest radius here is 4.8".
    6. A personal library: parts saved in one design, usable in all others.
    7. A shorter way to write parts, such as `plate = Extrude(Rectangle(80, 50), 6)`,
       with the Sliders and ids made by the program.
    8. Stated goals (size, number of holes, weight) that are checked on every edit.
    9. Click to point: a face or edge clicked in the editor is passed to the AI
       as a pick.
