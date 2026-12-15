# Solidweave

**An AI-first parametric CAD system.** Describe a part; an AI builds it as a
graph of named sliders and solids that you can read, adjust and export. Written
from scratch in Rust, with native support for NVIDIA's OpenUSD B-rep
(BrepArray) format.

![An electric surfboard in exploded view: deck pad, battery hatch, battery, controller, motor, shaft, impeller, jet nozzle, fins and hull](designs/e_surfboard_exploded.png)

*An electric surfboard: 33 exact solids from a graph of 318 nodes, with 16
sliders to adjust it. Claude wrote the graph, working from pictures of real boards, and sent
it through this project's MCP server. The picture was rendered in Blender; the
part is in [`designs/`](designs/). It is a shape study: buoyancy, strength and
sealing are not calculated.*

## Why a CAD system for AI

Most CAD programs were made for a mouse. Here the part itself is text that a
language model can read and write whole:

```
n0 = Slider(name="plate width", value=60, range=10..100)
n1 = Slider(name="plate depth", value=40, range=10..100)
n2 = Rectangle(x=n0.N, y=n1.N)
n3 = Circle(x=n0.N / 2, y=n1.N / 2, radius=min(n0.N, n1.N) / 4)
n4 = Difference(outer=n2.R, holes=n3.C)
n5 = Extrude(name="plate", profile=n4.P, height=6)
```

Sliders hold what you may want to change. Formulas hold what follows from that:
the hole above stays centred whatever the plate's size.

- **The AI edits the design, not the geometry.** It adds nodes, wires them and
  sets sliders. The kernel makes the solids, so what comes out is exact B-rep
  geometry and stays parametric.
- **One command API for everyone.** The canvas, the built-in assistant and
  outside AI clients make the same edits and meet the same rules. A refused
  edit says why and what would work.
- **The AI can check its own work.** `check` reports what the graph makes, with
  volumes, sizes and separate pieces, and lists every problem. `check_fit` finds
  parts that overlap, now and with each slider at either end of its range.
- **The AI can see.** `render` gives it a picture from any side, or cut open,
  with a legend of which colour is which part.
- **You stay in control.** The numbers that matter are named sliders you can drag
  afterwards. The editor shows the part while it is being built, and if you
  change it meanwhile, the AI's next edit is refused and it is told what you
  changed.

![The surfboard cut open along its middle, as the AI sees it: hatched cut faces show the battery, controller, motor, shaft, impeller and jet duct inside the hull](designs/e_surfboard_section.png)

*What `render` shows the AI: the surfboard cut open at `y=0`.*

## Design with an AI

Install [Rust](https://rustup.rs) and clone this repository. Then use either
way below, or both on the same file.

### From Claude Code, or any MCP client

This needs no API key of its own. From the repository:

```
cargo install --path cad_app --bin solidweave-mcp --locked
```

Claude Code finds the server through `.mcp.json` when it runs in this
repository. Elsewhere, register it:

```
claude mcp add solidweave -- solidweave-mcp
```

Then ask for a part and say where to save it:

> Design an L-bracket, 60 × 40 × 5 mm, with two 6 mm holes in each leg. Save it
> as `bracket.swv` and export it to `bracket.usda`.

To watch, open the same `.swv` file in the editor (`cargo run -p cad_app`). It
reloads on every change. Install the server again after its code changes.

| Tools | What they do |
|---|---|
| `open`, `export` | Open or start a `.swv` file; write `.usda`, `.usdc` or `.stl` |
| `guide`, `get_graph` | How graphs work and every node type; the graph as text |
| `write_graph`, `patch` | Write a whole part; make several edits, or none if one fails |
| `add_node`, `remove_node`, `connect`, `set_input`, `disconnect`, `set_slider`, `set_name` | Single edits; `set_input` gives a number or a formula |
| `restore` | Go back to an earlier revision, with its layout |
| `check`, `inspect` | What the graph makes and what is wrong; what one node makes |
| `check_fit` | Which parts overlap, and what breaks at the ends of the sliders' ranges |
| `render` | A picture: nine views, sections, chosen parts, close-ups |

### In the editor

Set `ANTHROPIC_API_KEY` to your Anthropic API key, run `cargo run -p cad_app`,
open View → AI assistant, and describe a part or a change. When the AI stops,
the graph is evaluated and every solid is checked against NVIDIA's BrepArray
rules. Problems go back to the AI to fix, up to three times. Its whole turn is
one undo step.

![Solidweave editor: a node graph on the left builds a machined block; the 3D preview is on the right and the graph's text form, which an AI reads, at the bottom](docs/screenshot.png)

*The editor with the machined-block example. The text at the bottom is what the
AI reads, and also the file format.*

![Animation: an open box with mounting holes is built up in the editor and its sliders change hole size, width and height, the preview following each edit](docs/demo.gif)

*A box with four mounting holes, edited from outside the editor. Each change
rewrites the open `.swv` file, as the MCP tools do, and the editor reloads it.*

### How good is the AI at it?

Not measured yet. The assistant is an early feature, tested with recorded
replies rather than many real prompts. The measuring tool is ready: `measure_ai`
gives it 29 fixed prompts, from a plain plate to a pipe tee with a slanted
branch, and compares each part with a reference by volume, size, pieces,
hollows and where its features are.

```
cargo run -p cad_app --bin measure_ai                  # list the prompts; free
cargo run -p cad_app --bin measure_ai -- plate washer  # run two of them
cargo run -p cad_app --bin measure_ai -- all           # run them all
```

Running prompts needs `ANTHROPIC_API_KEY` and is billed to its account; the
summary gives the tokens used and their cost. Every message is kept in `out/`.

## Without an AI

Everything works by hand too. `cargo run -p cad_app` opens the editor on an
example, and File → Examples has three more. Right-click to add or name a node
or to type a number or formula for an input, drag between pins to wire, drag a
slider and the part updates. The editor saves
each change to an open file as you make it (File → Autosave turns this off).

## What is inside

| Crate | What it is |
|---|---|
| `node_graph` | Dataflow graph in the style of Grasshopper, its text form, and the command API the AI uses. |
| `mini_brep` | B-rep kernel: planes, cylinders, cones, spheres, tori; extrude, revolve, and booleans at any angle, such as slanted holes and crossing pipes; volume and area; validation. |
| `usd_brep` | Reads, writes and validates BrepArray files, text (`.usda`) and binary (`.usdc`). |
| `cad_app` | The editor, the AI assistant, the MCP server and `measure_ai`. |

Only `cad_app` has external dependencies (eframe/egui, egui-snarl, rfd, ureq,
serde_json, png and base64); the other three use the standard library alone.

`cargo test --workspace` runs every test. See
[`00_PROJECT_OVERVIEW.md`](00_PROJECT_OVERVIEW.md) for the architecture,
verified results and roadmap.

## Relationship to NVIDIA

This is original work, **compatible with** NVIDIA's OpenUSD B-rep schema
and checked against NVIDIA's own tools. It is not affiliated with or
endorsed by NVIDIA.

- **File format:** `usd_brep` implements NVIDIA's BrepArray schema exactly,
  so files work in NVIDIA's tools. The Rust code is written from the schema.
- **Validator:** modelled on NVIDIA's `brep_validator.py` (same `BA_xxx`
  codes), reimplemented in Rust. It agrees with NVIDIA's validator on 132 of
  132 of NVIDIA's sample files, and on 24 files made to break the rules that
  those do not.
- **Kernel, graph and editor:** our own designs. Our exported solids load
  into NVIDIA's SMLib kernel as valid solids with matching volumes (all 32
  demo solids and 1200 files of random ones) and pass SMLib's full geometry
  checks (all demos, 1198 of the 1200 random files), and our booleans give the
  same volumes as SMLib's (39 of 39, 33 of them with curved faces). That is how we
  check correctness. No SMLib code is included.

Future features ported from NVIDIA's code follow one rule: their code is the
specification and the reference to test against, and the Rust version is
designed from scratch. See `NOTICE` for attribution under Apache-2.0.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution you
submit for inclusion in this project, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.

The NVIDIA test files in `usd_brep/tests/fixtures/` stay under NVIDIA's
Apache-2.0 licence (see the `NOTICE.md` there), and `NOTICE` lists everything
that derives from NVIDIA's usd-brep and from csg.js.
