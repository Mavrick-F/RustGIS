# rustgis-server (prototype)

One program that serves the layers of a RustGIS project over HTTP, three ways at once:

- **Esri FeatureServer REST API**: metadata, `query` (PBF, Esri JSON, GeoJSON), `applyEdits` and the
  older edit calls, attachments, uploads, `createReplica` and `synchronizeReplica` (JSON), tokens.
- **OGC API Features**, Parts 1 and 2, read-only.
- **OGC API Tiles**, vector tiles on the WebMercatorQuad grid.

It is a prototype on a fork, not a commitment of RustGIS (`ROADMAP.md` lists a server under
Exploratory). It has no TLS: put a proxy that has it in front of a server others reach.

```
cargo run --release -p rustgis-server                     # the World Atlas sample
cargo run --release -p rustgis-server -- city.rgis        # a project
```

It prints the addresses to paste into a client. Its own page (`/`) shows a map that follows edits.

## How it works

- One **writer** thread runs each edit as the command the desktop app runs for it (`edit.addFeature`,
  `edit.setGeometry`, `edit.setValue`, `edit.delete`), under an agent scope that allows edits of the
  project and nothing else. The commands run on a workbench, a second `Session` of the project whose
  layers hold only the feature being edited and its neighbours, so an edit's cost doesn't grow with
  the layer; its rules, domains and coordinate system apply as in the app.
- Readers share a **snapshot** of the layers. A layer's copy shares its storage with the one before,
  so a snapshot costs what the edit changed. A request's edits are seen all together or not at all.
- Edits, attachments, accounts, permissions and replicas are kept in **one SQLite file** beside the
  project (`city.rgis.server.sqlite`). An edit is answered once it is on the disk. The project file is
  never written: `rustgis-server export new.rgis city.rgis` writes a copy with the edits in it.
- The server adds six columns to the layers it serves: `OBJECTID`, `GlobalID`, and who made and last
  edited each feature and when. The export leaves them out unless asked (`--keep-ids`).
- Whatever an answer or an edit loses is said with RustGIS's loss codes: in the `X-RustGIS-Loss`
  header, in `rustgisLosses`, and in the layer's description.

## Who may do what

On this computer alone (the default address) with no accounts, everyone reads and edits. Reached by
others (`--host`), everyone reads and no one edits until there are accounts. Once there is one, an
account is needed, except where `--anonymous` or a permission says otherwise.

```
rustgis-server user add ann --role editor city.rgis
rustgis-server permit Parcels ann read city.rgis
rustgis-server permit Parks anonymous read city.rgis
```

Esri clients sign in with a token, others with HTTP Basic. A web page of another site can't call the
server unless `--allow-origin` names it.

## What it doesn't do

- **Offline maps in Field Maps and ArcGIS Pro**: they download a database in a format of Esri's that
  isn't published. Replicas are JSON only; the request is refused by name.
- Standalone tables, raster layers, relationships, versions, true curves, heights and measures.
- `having`, `time`, and spatial relations other than intersects, contains, within and boxes: refused.
- Editing through OGC API; HTML pages of the OGC and Esri addresses.
- Layers read in place from their source: load them whole first.
- More than one map of a project.
- Low-zoom vector tiles of dense layers are large: features smaller than a tile unit are left out,
  and nothing else is thinned.

## Where its answers differ from Esri's

Compared on 500,000 King County parcels with the Esri service they come from:

- A layer in a system with another datum (NAD83) is shifted to WGS 84 for `outSR` 4326 or 102100, as
  RustGIS does everywhere; Esri's service gave the same places unshifted, about 1.3 m away.
- `returnDistinctValues` and grouping tell `Seattle` from `SEATTLE`; Esri's hosted service doesn't.
