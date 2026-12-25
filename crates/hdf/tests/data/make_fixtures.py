"""Makes the .h5 files next to it with h5py, and the .tsv files of what they hold as HDF5's own
library reads it. Run after make_fixtures.c: python make_fixtures.py (h5py 3.16, HDF5 2.0)."""
import ctypes
import glob
import os

import h5py
import numpy as np
from h5py import h5d, h5f, h5p, h5s, h5t

HERE = os.path.dirname(os.path.abspath(__file__))
GRID = np.cumsum(np.random.default_rng(1).integers(-3, 4, (26, 19)), axis=1).astype("<i2")


def grids(f):
    f["contiguous"] = GRID.astype(">f8")
    f["scalar"] = 3.25
    f.create_dataset("null", data=h5py.Empty("f4"))
    f.create_dataset("empty", shape=(0, 5), dtype="i2", maxshape=(None, 5), chunks=(2, 5))
    f.create_dataset("unwritten", shape=(4, 5), dtype="i2", fillvalue=-7)
    layout = h5p.create(h5p.DATASET_CREATE)
    layout.set_layout(h5d.COMPACT)
    d = h5d.create(f.id, b"compact", h5t.STD_U16BE, h5s.create_simple((5, 3)), layout)
    d.write(h5s.ALL, h5s.ALL, np.arange(15, dtype="u2").reshape(5, 3))
    kinds = {"fixed": None, "rows": (None, 19), "columns": (30, None), "both": (None, None)}
    for name, maxshape in kinds.items():
        f.create_dataset(name, data=GRID, chunks=(4, 3), maxshape=maxshape)
        d = f.create_dataset(name + "_z", shape=GRID.shape, dtype=">i4", fillvalue=9, chunks=(4, 3), maxshape=maxshape,
                             compression=6, shuffle=True, fletcher32=True)
        d[5:14, 7:15] = GRID[5:14, 7:15]
    f.create_dataset("single", data=GRID, chunks=(26, 19))
    f.create_dataset("single_z", data=GRID, chunks=(30, 20), maxshape=(30, 20), compression=4)
    layout = h5p.create(h5p.DATASET_CREATE)
    layout.set_chunk((4, 3))
    layout.set_alloc_time(h5d.ALLOC_TIME_EARLY)
    d = h5d.create(f.id, b"implicit", h5t.STD_I16LE, h5s.create_simple(GRID.shape, (30, 20)), layout)
    d.write(h5s.ALL, h5s.ALL, GRID)
    many = np.arange(1100) % 251
    f.create_dataset("paged", data=many.astype("u1"), chunks=(1,))
    f.create_dataset("long", data=many.astype("u1")[:500], chunks=(1,), maxshape=(None,))
    d = f.create_dataset("shrunk", data=GRID, chunks=(4, 3), maxshape=(None, None))
    d.resize((9, 10))
    f.create_dataset("cube", data=np.arange(5 * 6 * 7, dtype=">u2").reshape(5, 6, 7), chunks=(2, 4, 3), maxshape=(5, None, 7))
    d = f.create_dataset("masked", shape=(8, 6), dtype="<i2", chunks=(4, 3), compression=1, shuffle=True)
    d.id.write_direct_chunk((4, 3), GRID[:4, :3].tobytes(), filter_mask=3)


def types(f):
    g = f.create_group("types")
    for kind in ("i1", "u2", "i8", "u8"):
        info = np.iinfo(kind)
        g[kind] = np.array([info.min, info.max, 0, 5], dtype=">" + kind)
    g["f2"] = np.array([0, -0.0, 1.5, -np.inf, 6e-8, 65504], dtype=">f2")
    colour = h5py.enum_dtype({"RED": 0, "GREEN": 1, "BLUE": -42}, basetype=">i2")
    g.create_dataset("enum", data=np.array([0, -42, 7], ">i2"), dtype=colour)
    inner = [("x", "u1"), ("y", "<f4")]
    record = np.dtype([("a", "<i4"), ("b", ">f8"), ("s", "S5"), ("list", "<i2", (2, 3)), ("in", inner)])
    rows = np.zeros(4, record)
    rows["a"], rows["b"], rows["s"] = range(4), [0.5, 1, 2, 3], [b"x", b"hello", b"", b"ab"]
    rows["list"], rows["in"]["y"] = np.arange(24).reshape(4, 2, 3), 7.5
    g.create_dataset("compound", data=rows, chunks=(3,), compression=1)
    g.create_dataset("text", data=["héllo", "", "z"], dtype=h5py.string_dtype())
    d = g.create_dataset("lists", (3,), dtype=h5py.vlen_dtype(">i4"))
    d[0], d[2] = [1, 2, 3], [9]
    g.create_dataset("objects", data=np.array([f["cube"].ref, h5py.Reference()], dtype=h5py.ref_dtype))
    region = f["cube"].regionref[1:3, 2, 1:4]
    g.create_dataset("regions", data=np.array([region], dtype=h5py.regionref_dtype))


def revised_references(name):
    """References as HDF5 1.12 writes them, which h5py has no calls for."""
    library = ctypes.CDLL(glob.glob(os.path.join(os.path.dirname(h5py.__file__), "../h5py.libs/libhdf5-*.so*"))[0])
    hid, none = ctypes.c_int64, ctypes.c_int64(0)
    for function in ("H5Tvlen_create", "H5Dcreate2", "H5Screate_simple"):
        getattr(library, function).restype = hid
    library.H5open()
    reference = hid(hid.in_dll(library, "H5T_STD_REF_g").value)

    class List(ctypes.Structure):
        _fields_ = [("len", ctypes.c_size_t), ("data", ctypes.c_void_p)]

    with h5py.File(name, "w", libver="v112") as f:
        f["values"] = GRID
        f["values"].attrs["units"] = "m"
        region = h5s.create_simple(GRID.shape)
        region.select_hyperslab((1, 2), (2, 3), (2, 2), (1, 2))
        references = ((ctypes.c_uint8 * 64) * 3)()
        at = hid(f.id.id)
        library.H5Rcreate_object(at, b"/values", none, references[0])
        library.H5Rcreate_region(at, b"/values", hid(region.id), none, references[1])
        library.H5Rcreate_attr(at, b"/values", b"units", none, references[2])
        lists = List(3, ctypes.addressof(references))
        for path, kind, count, data in (
            (b"plain", reference, 3, references),
            (b"lists", hid(library.H5Tvlen_create(reference)), 1, ctypes.byref(lists)),
        ):
            space = hid(library.H5Screate_simple(1, (ctypes.c_uint64 * 1)(count), None))
            dataset = hid(library.H5Dcreate2(at, path, kind, space, none, none, none))
            library.H5Dwrite(dataset, kind, none, none, none, data)
            library.H5Dclose(dataset)


def checked(name):
    """Every byte that says something is under a checksum: no list or text of any length."""
    values = np.arange(48, dtype="i4").reshape(8, 6) * 7 - 100
    with h5py.File(name, "w", libver=("v110", "v110")) as f:
        for kind, limit in (("fixed", (8, 6)), ("extensible", (None, 6)), ("tree", (None, None))):
            f.create_dataset(kind, data=values, chunks=(4, 3), maxshape=limit, fletcher32=True, compression="gzip")
        f.create_dataset("single", data=values, chunks=(8, 6), fletcher32=True)
        part = f.create_dataset("group/part", (20,), chunks=(5,), dtype="f8", fillvalue=-1, fletcher32=True)
        part[7] = 3.5
        for i in range(10):
            part.attrs[f"a{i}"] = i * 1.5


def names(f, version):
    f.attrs["title"] = "small"
    f.attrs["numbers"] = np.arange(3, dtype=">f4")
    dense = f.create_group("dense")
    for i in range(20):
        dense.attrs[f"a{i:02}"] = np.arange(i, dtype="<i2")
    if version == "latest":  # Older files hold no attribute this large.
        dense.attrs["huge"] = np.arange(5000, dtype="<i4")
    many = f.create_group("many", track_order=True)
    for i in range(40):
        many[f"n{i * 7 % 40:02}"] = h5py.SoftLink("/cube")
    links = f.create_group("links")
    links["soft"] = h5py.SoftLink("../dangling")
    links["down"] = h5py.SoftLink("sub/value")
    links["sub/value"] = 1
    links["loop"] = h5py.SoftLink("/links/loop")
    links["outside"] = h5py.ExternalLink("other.h5", "/a/b")
    links["up"] = f["/"]
    latin1 = f.create_group("latin1")
    latin1.id.links.create_soft("Höhe".encode("latin-1"), b"/cube")
    latin1.attrs["text"] = np.array("Höhe".encode("latin-1"), "S4")


def fnv(data):
    value = 0xCBF29CE484222325
    for byte in data:
        value = (value ^ byte) * 0x100000001B3 % 2**64
    return value


def fixed_size(t):
    kind = t.get_class()
    if kind == h5t.COMPOUND:
        return all(fixed_size(t.get_member_type(i)) for i in range(t.get_nmembers()))
    return kind not in (h5t.VLEN, h5t.REFERENCE) and not (kind == h5t.STRING and t.is_variable_str())


def expected(path):
    """A line for each dataset: its path, shape and a hash of its bytes in the file's type."""
    lines = []

    def visit(name, item):
        if not isinstance(item, h5py.Dataset) or item.shape is None or not fixed_size(item.id.get_type()):
            return
        t = item.id.get_type()
        raw = np.zeros(int(np.prod(item.shape)) * t.get_size(), "u1")
        if raw.size:
            item.id.read(h5s.ALL, h5s.ALL, raw, mtype=t)
        shape = ",".join(map(str, item.shape))
        lines.append(f"/{name}\t{shape}\t{fnv(raw.tobytes()):016x}\n")

    with h5py.File(path) as f:
        f.visititems(visit)
    with open(path[:-3] + ".tsv", "w") as out:
        out.writelines(lines)


os.chdir(HERE)
for name, version in (("old", "earliest"), ("new", "latest")):
    with h5py.File(name + ".h5", "w", libver=(version, "latest")) as f:
        grids(f)
        types(f)
        names(f, version)
with h5py.File("user_block.h5", "w", userblock_size=512, libver="earliest") as f:
    f["values"] = GRID
    f.create_dataset("chunks", data=GRID, chunks=(8, 8))
revised_references("references.h5")
checked("checked.h5")
for path in sorted(glob.glob("*.h5")):
    # h5py's HDF5 2.0 can't read image.h5; its values are those of edges.h5.
    if path not in ("outside.h5", "image.h5"):
        expected(path)
for name in ("outside.tsv", "image.tsv"):
    open(name, "w").close()
