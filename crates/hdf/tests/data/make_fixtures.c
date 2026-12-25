/* Makes the test files h5py can't: h5cc make_fixtures.c -o make_fixtures && ./make_fixtures
   (libhdf5 1.10). make_fixtures.py then writes down what they hold. */
#include "hdf5.h"
#include <stdio.h>
#define N 26
#define M 19
static short grid[N][M];

static hid_t file(const char *name, hid_t create, int latest) {
    hid_t access = H5Pcreate(H5P_FILE_ACCESS);
    H5Pset_fclose_degree(access, H5F_CLOSE_STRONG);
    if (latest) H5Pset_libver_bounds(access, H5F_LIBVER_LATEST, H5F_LIBVER_LATEST);
    return H5Fcreate(name, H5F_ACC_TRUNC, create, access);
}

static void add(hid_t at, const char *name, hid_t type, hid_t from, hid_t space, hid_t create, const void *data) {
    hid_t d = H5Dcreate2(at, name, type, space, H5P_DEFAULT, create, H5P_DEFAULT);
    if (data) H5Dwrite(d, from, H5S_ALL, H5S_ALL, H5P_DEFAULT, data);
    H5Dclose(d);
}

/* Chunks cut by the dataset's edge that skip the filters. */
static void edges(void) {
    hid_t f = file("edges.h5", H5P_DEFAULT, 1);
    hsize_t dims[2] = {N, M}, chunk[2] = {4, 3}, large[2] = {30, 20};
    hsize_t max[4][2] = {{N, M}, {H5S_UNLIMITED, M}, {H5S_UNLIMITED, H5S_UNLIMITED}, {30, 20}};
    const char *names[] = {"fixed", "rows", "both", "single"};
    for (int i = 0; i < 4; i++) {
        hid_t create = H5Pcreate(H5P_DATASET_CREATE);
        H5Pset_chunk(create, 2, i == 3 ? large : chunk);
        H5Pset_shuffle(create);
        H5Pset_deflate(create, 3);
        H5Pset_chunk_opts(create, H5D_CHUNK_DONT_FILTER_PARTIAL_CHUNKS);
        add(f, names[i], H5T_STD_I16LE, H5T_NATIVE_SHORT, H5Screate_simple(2, dims, max[i]), create, grid);
    }
    H5Fclose(f);
}

/* Superblock version 1, and B-trees of several levels. */
static void small_nodes(void) {
    hid_t create = H5Pcreate(H5P_FILE_CREATE), chunked = H5Pcreate(H5P_DATASET_CREATE);
    H5Pset_sym_k(create, 2, 1);
    H5Pset_istore_k(create, 1);
    hid_t f = file("small_nodes.h5", create, 0);
    hsize_t dims[2] = {N, M}, chunk[2] = {5, 4};
    H5Pset_chunk(chunked, 2, chunk);
    add(f, "deep", H5T_STD_I16BE, H5T_NATIVE_SHORT, H5Screate_simple(2, dims, 0), chunked, grid);
    for (int i = 0; i < 20; i++) {
        char name[20];
        sprintf(name, "m%d", i * 7 % 20);
        add(f, name, H5T_STD_I8LE, H5T_NATIVE_INT, H5Screate(H5S_SCALAR), 0, &i);
    }
    H5Fclose(f);
}

static void types(void) {
    hid_t f = file("types.h5", H5P_DEFAULT, 0);
    hsize_t dims[1] = {6};
    double x[6] = {0, 1, -2.5, 0.0123456789, 1e30, -1e-30};
    int n[6] = {-5, 4, 3, -2, 1, 0};
    hid_t s = H5Screate_simple(1, dims, 0);
    add(f, "vax_f", H5T_VAX_F32, H5T_NATIVE_DOUBLE, s, 0, x);
    add(f, "vax_d", H5T_VAX_F64, H5T_NATIVE_DOUBLE, s, 0, x);
    add(f, "x87", H5T_NATIVE_LDOUBLE, H5T_NATIVE_DOUBLE, s, 0, x);
    hid_t quad = H5Tcopy(H5T_NATIVE_DOUBLE);
    H5Tset_size(quad, 16);
    H5Tset_precision(quad, 128);
    H5Tset_fields(quad, 127, 112, 15, 0, 112);
    H5Tset_ebias(quad, 16383);
    H5Tset_order(quad, H5T_ORDER_BE);
    add(f, "quad", quad, H5T_NATIVE_DOUBLE, s, 0, x);
    hid_t whole = H5Tcopy(H5T_IEEE_F64LE);
    H5Tset_norm(whole, H5T_NORM_NONE);
    add(f, "no_implied_bit", whole, H5T_NATIVE_DOUBLE, s, 0, x);
    hid_t odd = H5Tcopy(H5T_STD_I64BE);
    H5Tset_precision(odd, 37);
    H5Tset_offset(odd, 11);
    H5Tset_pad(odd, H5T_PAD_ONE, H5T_PAD_BACKGROUND);
    add(f, "bits_37", odd, H5T_NATIVE_INT, s, 0, n);
    H5Fclose(f);
}

/* Header messages kept once for several objects, in a list (0) and a B-tree (1). */
static void shared(int tree) {
    hid_t create = H5Pcreate(H5P_FILE_CREATE);
    H5Pset_shared_mesg_nindexes(create, 2);
    H5Pset_shared_mesg_index(create, 0, H5O_SHMESG_DTYPE_FLAG | H5O_SHMESG_FILL_FLAG | H5O_SHMESG_SDSPACE_FLAG, 10);
    H5Pset_shared_mesg_index(create, 1, H5O_SHMESG_ATTR_FLAG | H5O_SHMESG_PLINE_FLAG, 10);
    if (tree) H5Pset_shared_mesg_phase_change(create, 3, 2);
    hid_t f = file(tree ? "shared_tree.h5" : "shared_list.h5", create, tree);
    hsize_t dims[2] = {N, M}, chunk[2] = {13, 10}, six[1] = {6};
    for (int i = 0; i < 4; i++) {
        char name[20];
        int fill = i / 2 + 3;
        hid_t chunked = H5Pcreate(H5P_DATASET_CREATE);
        H5Pset_chunk(chunked, 2, chunk);
        H5Pset_deflate(chunked, 2);
        H5Pset_fill_value(chunked, H5T_NATIVE_INT, &fill);
        sprintf(name, "d%d", i);
        add(f, name, i % 2 ? H5T_STD_I32BE : H5T_STD_I16LE, H5T_NATIVE_SHORT, H5Screate_simple(2, dims, 0), chunked, i == 3 ? 0 : grid);
        hid_t d = H5Dopen2(f, name, 0);
        for (int a = 0; a < 4; a++) {
            int values[6] = {a, 1, 2, 3, 4, 5};
            sprintf(name, "a%d", a);
            hid_t attribute = H5Acreate2(d, name, H5T_STD_I32LE, H5Screate_simple(1, six, 0), 0, 0);
            H5Awrite(attribute, H5T_NATIVE_INT, values);
        }
    }
    H5Fclose(f);
}

/* A group whose names are kept compressed. */
static void packed_names(void) {
    hid_t f = file("packed_names.h5", H5P_DEFAULT, 0), create = H5Pcreate(H5P_GROUP_CREATE);
    H5Pset_deflate(create, 6);
    H5Pset_link_phase_change(create, 4, 2);
    H5Pset_link_creation_order(create, H5P_CRT_ORDER_TRACKED | H5P_CRT_ORDER_INDEXED);
    hid_t g = H5Gcreate2(f, "packed", 0, create, 0);
    char name[6000];
    for (int i = 0; i < 60; i++) {
        sprintf(name, "link%d", i * 7 % 60);
        H5Lcreate_soft("/packed", g, name, 0, 0);
    }
    for (int i = 0; i < 5000; i++) name[i] = 'q';
    name[5000] = 0;
    H5Lcreate_soft("/packed", g, name, 0, 0);
    H5Fclose(f);
}

static void virtual(void) {
    hid_t f = file("virtual.h5", H5P_DEFAULT, 1);
    hsize_t ten[1] = {10}, stack[2] = {5, 10}, twenty[1] = {20};
    int values[70], fill = -1;
    char name[20];
    hid_t source = H5Screate_simple(1, ten, 0), target = H5Screate_simple(2, stack, 0);
    hid_t create = H5Pcreate(H5P_DATASET_CREATE);
    H5Pset_fill_value(create, H5T_NATIVE_INT, &fill);
    for (int k = 0; k < 4; k++) {
        hsize_t start[2] = {k, 0}, count[2] = {1, 1}, block[2] = {1, 10};
        for (int i = 0; i < 10; i++) values[i] = k * 100 + i;
        sprintf(name, "part_%d", k);
        add(f, name, H5T_STD_I32LE, H5T_NATIVE_INT, source, 0, values);
        H5Sselect_hyperslab(target, H5S_SELECT_SET, start, 0, count, block);
        H5Pset_virtual(create, target, ".", name, source);
    }
    add(f, "stack", H5T_STD_I32BE, H5T_NATIVE_INT, H5Screate_simple(2, stack, 0), create, 0);
    /* Every other element, of a dataset and of one that isn't there. */
    hid_t line = H5Screate_simple(1, twenty, 0);
    create = H5Pcreate(H5P_DATASET_CREATE);
    for (int k = 0; k < 2; k++) {
        hsize_t start = k, stride = 2, count = 10;
        H5Sselect_hyperslab(line, H5S_SELECT_SET, &start, &stride, &count, 0);
        H5Pset_virtual(create, line, ".", k ? "nothing" : "part_1", source);
    }
    add(f, "strided", H5T_STD_I32LE, H5T_NATIVE_INT, H5Screate_simple(1, twenty, 0), create, 0);
    /* A dataset for each row, without end. */
    hsize_t dims[2] = {4, 10}, max[2] = {H5S_UNLIMITED, 10}, start[2] = {0, 0}, step[2] = {1, 10};
    hsize_t count[2] = {H5S_UNLIMITED, 1}, block[2] = {1, 10}, chunk[2] = {2, 5};
    hid_t endless = H5Screate_simple(2, dims, max);
    H5Sselect_hyperslab(endless, H5S_SELECT_SET, start, step, count, block);
    create = H5Pcreate(H5P_DATASET_CREATE);
    H5Pset_virtual(create, endless, ".", "part_%b", source);
    add(f, "numbered", H5T_STD_I32LE, H5T_NATIVE_INT, H5Screate_simple(2, dims, max), create, 0);
    /* A growing dataset. */
    hsize_t grown[2] = {7, 10};
    hid_t chunked = H5Pcreate(H5P_DATASET_CREATE), growing = H5Screate_simple(2, grown, max);
    H5Pset_chunk(chunked, 2, chunk);
    for (int i = 0; i < 70; i++) values[i] = i;
    add(f, "growing", H5T_STD_I32LE, H5T_NATIVE_INT, growing, chunked, values);
    H5Sselect_hyperslab(growing, H5S_SELECT_SET, start, step, count, block);
    create = H5Pcreate(H5P_DATASET_CREATE);
    H5Pset_virtual(create, endless, ".", "growing", growing);
    add(f, "follows", H5T_STD_I32LE, H5T_NATIVE_INT, H5Screate_simple(2, dims, max), create, 0);
    H5Fclose(f);
}

/* Values in other files, none of which are there. */
static void outside(void) {
    hid_t f = file("outside.h5", H5P_DEFAULT, 1), create = H5Pcreate(H5P_DATASET_CREATE);
    hsize_t dims[1] = {20}, shape[3] = {3, N, M}, part[2] = {N, M};
    H5Pset_external(create, "a.raw", 8, 40);
    H5Pset_external(create, "b.raw", 0, H5F_UNLIMITED);
    add(f, "raw", H5T_STD_I32LE, H5T_NATIVE_INT, H5Screate_simple(1, dims, 0), create, 0);
    hid_t source = H5Screate_simple(2, part, 0), target = H5Screate_simple(3, shape, 0);
    double fill = -9;
    create = H5Pcreate(H5P_DATASET_CREATE);
    H5Pset_fill_value(create, H5T_NATIVE_DOUBLE, &fill);
    for (int k = 0; k < 3; k++) {
        hsize_t start[3] = {k, 0, 0}, count[3] = {1, N, M};
        char name[20];
        sprintf(name, "part-%d.h5", k);
        H5Sselect_hyperslab(target, H5S_SELECT_SET, start, 0, count, 0);
        H5Pset_virtual(create, target, name, "values", source);
    }
    add(f, "stack", H5T_IEEE_F32BE, H5T_NATIVE_FLOAT, H5Screate_simple(3, shape, 0), create, 0);
    H5Fclose(f);
}

/* Metadata left together at the file's end. */
static void image(void) {
    hid_t access = H5Pcreate(H5P_FILE_ACCESS), create = H5Pcreate(H5P_DATASET_CREATE);
    H5AC_cache_image_config_t config = {H5AC__CURR_CACHE_IMAGE_CONFIG_VERSION, 1, 0, H5AC__CACHE_IMAGE__ENTRY_AGEOUT__NONE};
    hsize_t dims[2] = {N, M}, chunk[2] = {4, 3};
    H5Pset_fclose_degree(access, H5F_CLOSE_STRONG);
    H5Pset_libver_bounds(access, H5F_LIBVER_LATEST, H5F_LIBVER_LATEST);
    H5Pset_mdc_image_config(access, &config);
    hid_t f = H5Fcreate("image.h5", H5F_ACC_TRUNC, H5P_DEFAULT, access);
    H5Pset_chunk(create, 2, chunk);
    add(f, "values", H5T_STD_I16LE, H5T_NATIVE_SHORT, H5Screate_simple(2, dims, 0), create, grid);
    H5Fclose(f);
}

int main(void) {
    for (int i = 0; i < N; i++)
        for (int j = 0; j < M; j++) grid[i][j] = (short)(i * 31 + j * j % 113);
    edges();
    small_nodes();
    types();
    shared(0);
    shared(1);
    packed_names();
    virtual();
    outside();
    image();
    return 0;
}
