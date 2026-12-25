# Coming from ArcGIS Pro

RustGIS opens the files of ArcGIS Pro 1 to 3 directly: projects (`.aprx`), maps (`.mapx`), layer
files (`.lyrx`), layouts (`.pagx`) and styles (`.stylx`). No ArcGIS license or installation is
needed. The files are only read, never changed; what you save is a RustGIS project (`.rgis`).

This page is the short version of a move. [ArcGIS Pro projects, layer files and
styles](workspace.md#arcgis-pro-projects-layer-files-and-styles) has the details.

## Open a project

- **Desktop**: **Open**, drop the file on the window, or **Project › New › ArcGIS Project…**, which
  also takes packages (`.ppkx`, `.mpkx`, `.lpkx`) and reads the map inside. Opening a package any
  other way adds its data only.
- **Browser**: the same, except packages. A browser can't follow the paths a project names on your
  disk, so layers arrive with their look and wait for their data. Layers of public web services
  load.
- **Phone**: open the file from the app. As in the browser, files the project names elsewhere
  aren't there.
- **Command line**: `rustgis-cli run --cmd 'project.importArcgis={"path": "town.aprx"}' --save town.rgis`
- **Python**: `s.run("project.importArcgis", path="town.aprx")` on a `rustgis.Session`.
- **AI Assistant and MCP**: ask for it. They call the same commands and ask before they read files.

The maps are added to the project you have open, and one Undo takes them out again.

## What is carried over

| In ArcGIS Pro | In RustGIS |
| --- | --- |
| Maps, group layers, drawing order, visibility, transparency, scale ranges | The same, with ArcGIS's meaning of a map scale kept |
| Symbols and renderers (single symbol, unique values, graduated colors and symbols, heat map and more) | Layer symbology, in ArcGIS's sizes |
| Labels, label classes, Maplex and Standard placement | RustGIS labels; placement follows its own engine |
| Arcade expressions | Run as Arcade |
| Definition queries, display filters, field aliases, pop-ups | The same |
| Bookmarks, reference scale, rotation, coordinate system | The same |
| Layouts with map frames, legends, north arrows, scale bars, text, pictures and map series | RustGIS layouts |
| Styles (`.stylx`) | Point, line and polygon symbols, and color schemes |
| Shapefiles, file geodatabases, GeoPackages, text and Excel files, rasters | Read where they are, by the paths in the project |
| Public map, feature, image, tile, WMS, WMTS, WFS and OGC API services | Read from their address |
| Web maps of ArcGIS Online or a portal | Opened from the item's address if it is public, or from its JSON |

## What is reported

Whatever RustGIS leaves out or draws differently is listed in the import's notes, by layer, each
with a [loss code](loss-codes.md) you can look up. Expect notes for these:

- **Data that isn't found**
  ([`dropped.unreadable-layer`](loss-codes.md#dropped.unreadable-layer)). The layer is kept with its
  look: use **Repair Data Source**, or give the files on import with `"sources"`.
- **Enterprise geodatabases**. A connection is saved without a password, for you to log in to.
- **Joins and relates**. A joined layer reads its own fields only.
- **3D scenes**, which open as flat maps, and charts, animations, toolboxes and tasks.
- **Finer settings** RustGIS has no match for, such as Maplex's rules of label placement, spread
  legends or masks. They are noted only where a file changes them from ArcGIS's defaults.
- **Fonts** of ArcGIS that aren't installed on your computer. A symbol font's characters (ESRI
  Default Marker, Wingdings and the like) are drawn from the font where it is installed; the project
  keeps the shapes its symbols use, not the font. Without it the notes name the font and count the
  symbols, which are drawn as plain shapes: install the font and import again. The browser can't read
  installed fonts, so import such a file in the desktop app.

## Convert a folder

**Project › New › Convert ArcGIS Files…** asks for a folder, and for another to put the results
in, and converts every ArcGIS Pro file and package in the first and the folders below it. The
command line and Python do the same with `project.convertArcgis`:

```sh
rustgis-cli run --cmd 'project.convertArcgis={"path": "maps", "folder": "converted"}'
```

It keeps the folder structure and leaves the originals alone. You get:

- a `.rgis` project for each file;
- `<name>.losses.json` beside it, with everything that file lost;
- `summary.csv` and `summary.json`, which list every file: its layers, its losses by code, and why
  a file couldn't be converted.

Sort `summary.csv` by its counts to see which projects need a person's eye first. Run the command again
after adding files: it keeps what it converted and goes on with the rest. `"overwrite": true`
converts all of them again. With `"url"` in place of `"path"`, it converts every public item of a
portal's group.

## What isn't read

ArcMap's files (`.mxd`, `.lyr`) and binary styles (`.style`) aren't read: open them in ArcGIS Pro
and save them as `.aprx`, `.lyrx` or `.stylx` first. Items that need a login aren't read either;
save the item's JSON as a file and import that.
