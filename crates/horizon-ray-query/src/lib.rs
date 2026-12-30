//! wgpu's opt-in to its experimental features, for ray queries: an unsafe call, which
//! horizon-client can't make itself.

/// What a device opened with `EXPERIMENTAL_RAY_QUERY` needs in its descriptor. Asked for only
/// when the player turns ray-traced shadows on.
pub fn experimental_features() -> wgpu::ExperimentalFeatures {
    // SAFETY: wgpu warns that experimental features may have bugs that reach undefined behaviour
    // through safe calls. Horizon accepts that only on request, for ray queries.
    unsafe { wgpu::ExperimentalFeatures::enabled() }
}
