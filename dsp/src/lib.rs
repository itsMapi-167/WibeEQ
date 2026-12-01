pub mod biquad;
pub mod chain;
pub mod convolution;
pub mod preset;
pub mod tone;
pub mod wav;

pub use biquad::{
    compute_coeffs, tilt_pair, BiquadCoeffs, BiquadState, FilterParams, FilterType, SmoothedFilter,
    DEFAULT_SHELF_SLOPE,
};
pub use chain::EqChain;
pub use convolution::StereoConvolver;
pub use preset::{Band, BandKind, Preset};
pub use tone::{ToneGen, ToneMode};
pub use wav::{read_wav, write_wav, WavFile};
