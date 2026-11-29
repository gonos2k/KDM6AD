#ifndef KDM6AD_RUST_H
#define KDM6AD_RUST_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum {
    KDM6_RUST_ABI_V1 = 1,
    KDM6_RUST_F32 = 1,
    KDM6_RUST_F64 = 2,
    KDM6_RUST_VALUE = 0,
    KDM6_RUST_JVP = 1,
    KDM6_RUST_VJP = 2,
    KDM6_RUST_LEGACY = 0,
    KDM6_RUST_PAIRED = 2,
    KDM6_RUST_NUMBER_VOLUME = 0,
    KDM6_RUST_NUMBER_DRY_MASS = 1
};

/*
 * Field-major buffers: each field stores a full (i,k,j) Fortran grid.
 * State: th qv qc qr qi qs qg nccn nc ni nr bg; forcing: rho pii p delz.
 * XLAND and precipitation fields use Fortran (i,j) order.
 * JVP seed: 12 state and 4 forcing directions. VJP seed: 12 output
 * state cotangents. The result lengths are respectively 12N and 16N.
 * Precipitation, if supplied: total, snow+ice, graupel, 3*im*jm doubles.
 * Doubles carry either precision's results. The arithmetic is selected once.
 */
typedef struct {
    uint32_t struct_size, version;
    size_t im, levels, jm;
    double dt, ncmin_land, ncmin_sea;
    uint32_t precision, mode, sedimentation, number_coordinate;
    const double *state;
    size_t state_len;
    const double *forcing;
    size_t forcing_len;
    const double *xland;
    size_t xland_len;
    const double *seed;
    size_t seed_len;
    double *output;
    size_t output_len;
    double *sensitivity;
    size_t sensitivity_len;
    double *precipitation;
    size_t precipitation_len;
} kdm6_rust_args_v1;

/*
 * 0: success; -1: invalid layout/options; -2: numerical/runtime failure;
 * -3: caught Rust panic. Outputs are written after a successful evaluation.
 * Null is allowed only for zero-length optional buffers. Output buffers must
 * be disjoint. The caller provides valid, aligned ranges for all lengths.
 * This symbol is the Rust ABI v1.
 */
int32_t kdm6_rust_eval_v1(const kdm6_rust_args_v1 *args);

/* Fixed-slot T/Q proposal in C order (2, column, level). The caller
 * supplies vapor[column,level] and active[column]. Output is rates. */
int32_t kdm6_rust_proposal_v1(size_t columns, size_t levels, const double *gradient,
    const double *vapor, const double *cumulative, const uint8_t *active,
    double step_scale, double dt, double *output);


/* One LC05-style f64 optics profile. Input holds bottom-first
 * THM,QV,P(Pa),QC,QI,QS,NC(raw),NI(raw),rho_d,FNM,FNP (each levels),
 * then interface geopotential (levels+1). When upper_count>0, append
 * fixed reference p_lay,p_half,T,Q (ref_levels,ref_levels+1,ref_levels,ref_levels).
 * Output and optional seed are T,Q,P(hPa),P_HALF(hPa),HYDRO6,HYDRO7,
 * DEFF6,DEFF7,CFRAC, top first. Output VJP is THM,QV,QC,QI,QS,NC raw,NI raw
 * in native order. Without seed supply NULL/0 for seed and gradient.
 * The caller provides valid aligned ranges; outputs are disjoint.
 */
typedef struct {
    uint32_t struct_size, version;
    size_t levels, ref_levels, upper_count;
    double alpha, t0, kappa, p0, g, xland, ncmin_land, ncmin_sea;
    const double *input;
    size_t input_len;
    const double *seed;
    size_t seed_len;
    double *profile;
    size_t profile_len;
    double *gradient;
    size_t gradient_len;
} kdm6_rust_optics_args_v1;

int32_t kdm6_rust_native_optics_v1(const kdm6_rust_optics_args_v1 *args);

/* One column's Huber/delta=1 pullback through external channel-major K.
 * total_support is the count on the full fixed mask across all columns.
 * The output has profile_words doubles in the same order as the K rows. */
int32_t kdm6_rust_rttov_k_pullback_v1(size_t channels, size_t profile_words,
    size_t total_support, const double *simulated, const double *observed,
    const uint8_t *admitted, const double *k, double *output);


#ifdef __cplusplus
}
#endif
#endif
