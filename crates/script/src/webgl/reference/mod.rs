//! The renderer as it was before shaders were compiled to lane programs:
//! a scalar interpreter ([`vm`]) and a rasterizer that shades one fragment
//! (or 2×2 quad) at a time ([`raster`]). Test builds only: the differential
//! tests and the micro-benchmark run it next to the production path.

pub mod raster;
pub mod vm;
