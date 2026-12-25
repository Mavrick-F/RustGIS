# rustgis-jpeg2000

A JPEG 2000 Part 1 (ISO/IEC 15444-1, ITU-T T.800) decoder in pure Rust, for codestreams and JP2
files. It reads only the window and the resolution asked for, never fetches anything itself, and
says which byte ranges it needs next, so the same code serves a local file, HTTP range requests
and the browser. No `unsafe`.

```rust
let image = Image::open(&source)?;
let request = Request { x, y, width: 512, height: 512, reduce: 2, ..Request::default() };
// Remote: fetch what `probe` names until it is complete.
let decoded = image.decode(&source, &request, &Control { threads: 4, cancel: None })?;
```

## What it reads

- All five progression orders and their changes (POC), COC, QCC, ROI (max-shift), packed packet
  headers (PPM, PPT), packet lengths (PLT, PLM) and tile-part lengths (TLM), SOP and EPH, all
  code-block styles, any subsampling and any image and tile offsets, tile-parts in any order.
- The 5/3 and 9/7 wavelets with RCT and ICT; samples up to 31 bits unsigned or 32 signed.
- JP2 boxes: `ihdr`, `colr`, `pclr`, `cmap`, `cdef`, GeoJP2 (`uuid`), GMLJP2 (`asoc`), `xml `.
- Damaged or cut files as far as they go, with a note for what is missing.

Not read, and refused with an error: Part 2 extensions, high-throughput JPEG 2000 (Part 15),
samples of more bits.

## Why not hayro-jpeg2000

`hayro-jpeg2000` 0.6.0 is a pure Rust decoder with a compatible licence, so it was measured first.
On three real Sentinel-2 L2A bands its pixels are identical to OpenJPEG's (`opj_decompress` 2.5.0,
one thread), and it is a little faster (single runs on a shared 4-core machine):

| Band | hayro | OpenJPEG |
|---|---|---|
| 60 m B04, 1830 x 1830 | 0.67 s | 1.52 s |
| 20 m B05, 5490 x 5490 | 6.33 s | 8.26 s |
| 10 m B04, 10980 x 10980 | 23.9 s | 26.5 s |

But it needs the whole file (120 MB for a 10 m band), decodes the whole image for any window, and
returns `f32`, which can't hold samples of more than 24 bits. Windows and byte ranges reach into
every stage of a decoder, so this one was written from the standard instead.

## Exactness

The standard allows small differences in lossy files. This decoder aims at OpenJPEG's pixels, not
only at the tolerances: 1/K of the 9/7 wavelet is 13318/16384 rather than 0.8128931, which is what
OpenJPEG's output fits. Lossless files leave no choice.

One known exception: OpenJPEG 2.5.0 misreads files that combine a region of interest (RGN) with
arithmetic coding bypass, even its own lossless ones. This crate returns their original pictures.

## Speed and memory

One thread, processor time (the machine was busy, so the wall clock says little), median of three;
OpenJPEG's is `opj_decompress` 2.5.0, user time, which includes writing its output:

| | This crate | OpenJPEG | Ratio |
|---|---|---|---|
| 20 m B05, whole | 6.2 s | 8.6 s | 0.72 |
| 10 m B04, whole | 23.2 s | 26.6 s | 0.87 |

Peak memory of the process, the file on disk (samples are returned as `i32`, 4 bytes each):

| | Samples | Peak | Processor time |
|---|---|---|---|
| 10 m B04, whole | 460 MB | 475 MB | 23.2 s |
| the same, 4 threads | 460 MB | 495 MB | |
| 10 m true colour, whole | 1,380 MB | 1,418 MB | 14.7 s |
| 10 m B04, 2048 x 2048 | 16 MB | 28 MB | 0.93 s |
| 10 m B04, 512 x 512 | 1 MB | 5.4 MB | 0.09 s |
| 10 m B04, whole at 1/16 | 1.8 MB | 5.2 MB | 0.08 s |

So read large images by window or at a lower resolution.

## Checking and timing

- `cargo test -p rustgis-jpeg2000` runs on the small files of `tests/files`, whose `make.py` made
  them with `opj_compress`; `expected.txt` holds hashes of OpenJPEG's samples.
- `cargo run --release -p rustgis-jpeg2000 --example against_openjpeg -- --reduce all --windows 20
  FILE...` compares files with `opj_decompress`; `--time 5` times both.
- `--example cost -- FILE [X Y WIDTH HEIGHT REDUCE [THREADS]]` measures one decode.
- `crates/jpeg2000/examples/speed.sh FILE...` takes the wall times on 1, 2 and 4 threads next to
  OpenJPEG's; run it on an idle machine.
- `--example round_trips -- FILE...` counts the round trips and bytes a remote file would take.
