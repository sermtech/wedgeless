//! The clean precision EQ: six bands, zero latency (dsp/CONTRACT.md, Built-in modules, eq).
//!
//! Bell, notch and band pass follow Aleksey Vaneev's BLT-domain design (biquad_voxengo.h v1.5,
//! https://github.com/avaneev/biquad-voxengo), implemented here from its published description, with a tuned
//! Nyquist skew table for the bell. Its licence notice:
//!
//! Copyright (c) 2026 Aleksey Vaneev
//!
//! Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
//! documentation files (the "Software"), to deal in the Software without restriction, including without limitation
//! the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to
//! permit persons to whom the Software is furnished to do so, subject to the following conditions:
//!
//! The above copyright notice and this permission notice shall be included in all copies or substantial portions of
//! the Software.
//!
//! THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO
//! THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
//! AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF
//! CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS
//! IN THE SOFTWARE.
//!
//! Shelves: Martin Vicanek, "Matched Two-Pole Shelving Filters" (rev. 2025-12-10), generalised to a design Q of
//! 0.3..=0.7071 (eq-filters/model/vicgen.py, m21c.py). Band pass: Vaneev's design with a tuned skew table rs(wn, Q).
//! Tilt: a second-order design matched at 4 tabulated frequencies (eq-match SPEC R1 and R2). All pass: RBJ.
use crate::error::DspError;
use crate::fade::Crossfade;
use crate::filters::{self, Alignment, Coefs, Corner, Shape};
use crate::model::ParamMap;
use crate::module::{
    BlockIo, Curve, Depends, Module, ParamInfo, ParamMeta, ProcessConfig, Scale, Unit, curve_axes, floor_db, nearest_step, parse_state,
};
use crate::settle;
use crate::smooth::{GAIN_SEGMENT, SmoothKind, Smoother};
use std::f64::consts::{LN_10, PI};
use std::sync::OnceLock;

mod tables;
pub use tables::{BP_Q, BP_RS, BP_WN, TILT_GAIN_DB, TILT_NODES, TILT_WN};

const NAME: &str = "eq";
const BANDS: usize = 6;
const CORE: usize = 5;
/// Bands 1-4 core, then output_db, then bands 5-6 core, then the extras of every band.
const OUTPUT: usize = 4 * CORE;
const LATE_CORE: usize = OUTPUT + 1;
const EXTRAS: usize = LATE_CORE + 2 * CORE;
const EXTRA: usize = 3;
const PARAM_COUNT: usize = EXTRAS + BANDS * EXTRA;
const RAMP_MS: f32 = 20.0;
const FADE_MS: f64 = 10.0;
const ON_STEPS: [f32; 2] = [0.0, 1.0];
const TYPE_STEPS: [f32; 9] = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
const SLOPE_STEPS: [f32; 6] = [6.0, 12.0, 18.0, 24.0, 36.0, 48.0];
const LAW_STEPS: [f32; 5] = [0.0, 1.0, 2.0, 3.0, 4.0];
const PLACE_STEPS: [f32; 5] = [0.0, 1.0, 2.0, 3.0, 4.0];
const ON_LABELS: [(f32, &str); 2] = [(0.0, "Off"), (1.0, "On")];
const TYPE_LABELS: [(f32, &str); 9] = [
    (0.0, "Bell"),
    (1.0, "Low shelf"),
    (2.0, "High shelf"),
    (3.0, "Notch"),
    (4.0, "Low cut"),
    (5.0, "High cut"),
    (6.0, "Band pass"),
    (7.0, "Tilt"),
    (8.0, "All pass"),
];
const SLOPE_LABELS: [(f32, &str); 6] =
    [(6.0, "6 dB/oct"), (12.0, "12 dB/oct"), (18.0, "18 dB/oct"), (24.0, "24 dB/oct"), (36.0, "36 dB/oct"), (48.0, "48 dB/oct")];
const LAW_LABELS: [(f32, &str); 5] = [(0.0, "Constant"), (1.0, "Light"), (2.0, "Proportional"), (3.0, "Strong"), (4.0, "Hybrid")];
const PLACE_LABELS: [(f32, &str); 5] = [(0.0, "Stereo"), (1.0, "Left"), (2.0, "Right"), (3.0, "Mid"), (4.0, "Side")];
const GAIN_TYPES: [f32; 5] = [0.0, 1.0, 2.0, 6.0, 7.0];
const Q_TYPES: [f32; 6] = [0.0, 1.0, 2.0, 3.0, 6.0, 8.0];
const SLOPE_TYPES: [f32; 2] = [4.0, 5.0];
const LAW_TYPES: [f32; 1] = [0.0];
const BAND_GROUPS: [&str; BANDS] = ["Band 1", "Band 2", "Band 3", "Band 4", "Band 5", "Band 6"];
const BELL: u32 = 0;
const LOW_SHELF: u32 = 1;
const HIGH_SHELF: u32 = 2;
const NOTCH: u32 = 3;
const LOW_CUT: u32 = 4;
const HIGH_CUT: u32 = 5;
const BAND_PASS: u32 = 6;
const TILT: u32 = 7;
const ALL_PASS: u32 = 8;
const STEREO: u32 = 0;
const LEFT: u32 = 1;
const RIGHT: u32 = 2;
const MID: u32 = 3;
const SIDE: u32 = 4;
/// Below this |gain| (dB) a bell, shelf or tilt is flat: design_band gives the identity, the band's SVF keeps its poles
/// with unity mix (svf_design).
const IDENTITY_DB: f64 = 1e-6;
/// The Q a shelf design uses is clamped to this range; the stored bn_q is unchanged.
const SHELF_Q_MIN: f64 = 0.3;
const SHELF_Q_MAX: f64 = 0.7071;
/// Bisection steps for the largest realisable shelf Nyquist skew in [0.5, 1].
const SHELF_BISECTIONS: usize = 12;
/// The scan from skew 1 down to 0.5 steps by 0.5 / SHELF_SCAN_STEPS = 1/32.
const SHELF_SCAN_STEPS: usize = 16;
/// The gains (dB) whose designs give a 0 dB band its poles by extrapolation.
const LIMIT_DB: f64 = 1e-3;
/// Designs are made at most once per this many gain segments while a value moves; the coefficients ramp linearly
/// across the span.
const DESIGN_SEGMENTS: usize = 4;
const SPAN: usize = DESIGN_SEGMENTS * GAIN_SEGMENT;
/// Vaneev's nominal skew: the bell's and the band pass's retry, and the notch.
const NOMINAL_RS: f64 = 2.0;
/// The tilt's design pivot range (Hz; the top is also limited to 0.45 fs).
const TILT_MIN_HZ: f64 = 50.0;
const TILT_MAX_HZ: f64 = 10_000.0;
/// The longest warm start of a new biquad slot (as filters.rs for the cut bands).
const WARM_MAX_S: f64 = 1.2;
/// Effective Q bounds of the Q law.
const Q_MIN: f64 = 0.1;
const Q_MAX: f64 = 20.0;

/// Bell skew table rs(wn, Q, gain), copied verbatim from eq-filters/model/bell_rs_table.json (generated by
/// eq-filters/model/m12_rstable.py: each node is the rs that minimises the max dB error to 0.45 fs at 48 kHz).
const RS_WN: [f64; 18] = [0.05, 0.1, 0.15, 0.2, 0.25, 0.3, 0.35, 0.4, 0.45, 0.5, 0.55, 0.6, 0.65, 0.7, 0.75, 0.8, 0.85, 0.9];
/// ln of the table's Q axis (0.1, 0.2, 0.35, 0.5, 0.707, 1, 1.5, 2, 3, 5, 10, 20 as stored in the json).
const RS_LN_Q: [f64; 12] = [-2.3025850929940455, -1.6094379124341003, -1.0498221244986778, -0.6931471805599453, -0.34672461308556435, 0.0, 0.4054651081081644, 0.6931471805599453, 1.0986122886681098, 1.6094379124341003, 2.302585092994046, 2.995732273553991];
const RS_GAIN_DB: [f64; 6] = [0.5, 3.0, 6.0, 12.0, 18.0, 24.0];
#[rustfmt::skip]
const RS: [[[f64; 6]; 12]; 18] = [
    [
        [1.7602, 1.7606, 1.7616, 1.7648, 1.7679, 1.7702],
        [1.7334, 1.7339, 1.7361, 1.7434, 1.7524, 1.76],
        [1.7148, 1.7155, 1.7174, 1.7248, 1.7348, 1.7453],
        [1.7055, 1.7059, 1.7077, 1.7144, 1.7235, 1.7341],
        [1.6977, 1.6982, 1.6999, 1.7057, 1.7137, 1.7232],
        [1.6908, 1.6913, 1.6931, 1.6982, 1.7051, 1.7134],
        [1.68, 1.6812, 1.6837, 1.6905, 1.697, 1.7038],
        [1.6675, 1.6691, 1.6729, 1.6837, 1.6917, 1.6982],
        [1.6469, 1.6481, 1.6523, 1.6671, 1.6824, 1.6909],
        [1.6215, 1.6226, 1.6262, 1.6402, 1.66, 1.678],
        [1.5947, 1.5957, 1.5983, 1.6084, 1.625, 1.6451],
        [1.5783, 1.5786, 1.5802, 1.5862, 1.5976, 1.6127],
    ],
    [
        [1.7792, 1.7786, 1.7781, 1.7765, 1.7747, 1.773],
        [1.7576, 1.7579, 1.7585, 1.7616, 1.7652, 1.7674],
        [1.7346, 1.7354, 1.7377, 1.7447, 1.7529, 1.7597],
        [1.7207, 1.7212, 1.7237, 1.7321, 1.7423, 1.7518],
        [1.7078, 1.7088, 1.7116, 1.7197, 1.7307, 1.7419],
        [1.6963, 1.6972, 1.6997, 1.708, 1.719, 1.7305],
        [1.6812, 1.6824, 1.6856, 1.6951, 1.7058, 1.717],
        [1.6676, 1.669, 1.6729, 1.6853, 1.6973, 1.7078],
        [1.6462, 1.6475, 1.652, 1.6667, 1.6835, 1.6961],
        [1.6202, 1.6213, 1.6254, 1.6397, 1.6597, 1.6784],
        [1.5934, 1.594, 1.5966, 1.6073, 1.624, 1.6445],
        [1.578, 1.5784, 1.5794, 1.5849, 1.5964, 1.6118],
    ],
    [
        [1.7825, 1.7826, 1.7816, 1.7792, 1.7759, 1.7727],
        [1.7678, 1.7677, 1.7676, 1.7672, 1.7668, 1.7667],
        [1.747, 1.7475, 1.7487, 1.7532, 1.7579, 1.7616],
        [1.7311, 1.732, 1.7343, 1.7415, 1.7498, 1.7565],
        [1.7161, 1.7171, 1.7197, 1.7286, 1.7394, 1.7492],
        [1.7006, 1.7017, 1.7048, 1.7147, 1.7272, 1.7395],
        [1.6825, 1.6835, 1.6871, 1.6988, 1.7119, 1.7252],
        [1.6677, 1.6691, 1.6733, 1.6863, 1.7011, 1.7151],
        [1.6455, 1.6468, 1.651, 1.6663, 1.6845, 1.6998],
        [1.6189, 1.6201, 1.6237, 1.6385, 1.659, 1.6787],
        [1.5915, 1.5921, 1.595, 1.605, 1.6227, 1.6433],
        [1.5744, 1.5747, 1.5762, 1.5826, 1.5943, 1.61],
    ],
    [
        [1.7801, 1.7802, 1.7798, 1.7773, 1.7742, 1.7702],
        [1.7704, 1.77, 1.7693, 1.7674, 1.7651, 1.763],
        [1.7528, 1.753, 1.7535, 1.7553, 1.7571, 1.7585],
        [1.7377, 1.7383, 1.74, 1.7452, 1.7506, 1.7549],
        [1.7214, 1.7223, 1.7247, 1.7332, 1.7421, 1.7494],
        [1.7042, 1.7053, 1.7084, 1.719, 1.7313, 1.7418],
        [1.6833, 1.6844, 1.6883, 1.7009, 1.7155, 1.7295],
        [1.6676, 1.6688, 1.6729, 1.687, 1.7033, 1.7188],
        [1.6443, 1.6455, 1.6498, 1.6657, 1.6847, 1.7021],
        [1.617, 1.618, 1.6219, 1.637, 1.6577, 1.6786],
        [1.5886, 1.5897, 1.5921, 1.6029, 1.6206, 1.6418],
        [1.5707, 1.5711, 1.5728, 1.5799, 1.5913, 1.6076],
    ],
    [
        [1.7749, 1.7747, 1.7745, 1.7728, 1.7702, 1.7658],
        [1.7681, 1.7679, 1.7672, 1.7643, 1.761, 1.7575],
        [1.7544, 1.7543, 1.754, 1.7538, 1.7531, 1.7524],
        [1.7407, 1.741, 1.7419, 1.7448, 1.7473, 1.7497],
        [1.7245, 1.7253, 1.7271, 1.7339, 1.7406, 1.7458],
        [1.7066, 1.7073, 1.7101, 1.7202, 1.7312, 1.74],
        [1.6837, 1.6852, 1.6887, 1.7016, 1.7163, 1.7294],
        [1.6669, 1.6682, 1.6723, 1.6871, 1.7042, 1.7197],
        [1.6427, 1.6443, 1.6484, 1.6645, 1.6843, 1.703],
        [1.6143, 1.6154, 1.6196, 1.6348, 1.6564, 1.6782],
        [1.5846, 1.5857, 1.5884, 1.5998, 1.6179, 1.6399],
        [1.5672, 1.5676, 1.5692, 1.5753, 1.5883, 1.6045],
    ],
    [
        [1.767, 1.767, 1.7667, 1.7652, 1.763, 1.7596],
        [1.7623, 1.7621, 1.7615, 1.7587, 1.7548, 1.7506],
        [1.7517, 1.7515, 1.7511, 1.749, 1.7466, 1.7448],
        [1.7403, 1.7401, 1.7403, 1.741, 1.7413, 1.7417],
        [1.725, 1.7255, 1.7268, 1.7311, 1.7355, 1.7388],
        [1.7069, 1.7079, 1.7106, 1.7189, 1.7275, 1.7346],
        [1.6837, 1.6848, 1.6884, 1.7007, 1.7145, 1.7264],
        [1.6659, 1.6674, 1.6714, 1.6857, 1.7027, 1.7177],
        [1.6406, 1.6422, 1.6468, 1.6626, 1.6831, 1.7018],
        [1.6114, 1.6127, 1.6163, 1.6322, 1.6544, 1.6767],
        [1.5804, 1.5815, 1.5844, 1.5965, 1.6148, 1.6375],
        [1.5628, 1.5636, 1.5649, 1.5708, 1.5837, 1.6013],
    ],
    [
        [1.7569, 1.7571, 1.7568, 1.7556, 1.7539, 1.7506],
        [1.7536, 1.7535, 1.7526, 1.7502, 1.7465, 1.7417],
        [1.7458, 1.7455, 1.7447, 1.742, 1.7383, 1.7351],
        [1.7362, 1.736, 1.7357, 1.7344, 1.7331, 1.7317],
        [1.723, 1.7232, 1.7239, 1.7255, 1.7278, 1.7293],
        [1.7059, 1.7066, 1.7087, 1.7148, 1.7212, 1.7261],
        [1.6825, 1.6838, 1.6868, 1.6979, 1.7101, 1.7202],
        [1.6647, 1.6658, 1.6697, 1.6836, 1.6993, 1.7132],
        [1.6388, 1.6398, 1.6445, 1.6603, 1.6801, 1.6988],
        [1.6078, 1.6092, 1.6135, 1.6292, 1.6515, 1.6743],
        [1.5763, 1.5773, 1.5801, 1.5915, 1.6111, 1.6347],
        [1.5551, 1.5557, 1.5573, 1.5658, 1.5787, 1.5969],
    ],
    [
        [1.7445, 1.7445, 1.7443, 1.7436, 1.742, 1.7397],
        [1.7421, 1.7422, 1.7415, 1.7391, 1.7357, 1.7309],
        [1.7363, 1.736, 1.7352, 1.732, 1.7277, 1.7233],
        [1.729, 1.7288, 1.7281, 1.7255, 1.7225, 1.7195],
        [1.7181, 1.718, 1.7178, 1.7178, 1.7174, 1.717],
        [1.7029, 1.7033, 1.7042, 1.7079, 1.7121, 1.7149],
        [1.6802, 1.681, 1.6838, 1.693, 1.703, 1.7109],
        [1.6623, 1.6634, 1.6671, 1.6793, 1.6939, 1.7057],
        [1.6357, 1.6372, 1.6415, 1.6568, 1.6763, 1.6938],
        [1.6041, 1.6054, 1.6096, 1.6258, 1.6481, 1.671],
        [1.5699, 1.5714, 1.5745, 1.5871, 1.6075, 1.6316],
        [1.5486, 1.5492, 1.5513, 1.5594, 1.5734, 1.5924],
    ],
    [
        [1.7288, 1.7288, 1.7286, 1.7284, 1.727, 1.7254],
        [1.7275, 1.7272, 1.727, 1.725, 1.7221, 1.7177],
        [1.7236, 1.7233, 1.7226, 1.7195, 1.7149, 1.7095],
        [1.7181, 1.7179, 1.7172, 1.714, 1.7096, 1.7055],
        [1.7095, 1.7092, 1.709, 1.7069, 1.7049, 1.7027],
        [1.6967, 1.6969, 1.6974, 1.6987, 1.7001, 1.7008],
        [1.6764, 1.6767, 1.679, 1.6858, 1.6928, 1.6984],
        [1.659, 1.6599, 1.663, 1.6734, 1.6854, 1.6951],
        [1.6326, 1.634, 1.6381, 1.6525, 1.67, 1.6858],
        [1.6, 1.6015, 1.6058, 1.6216, 1.6439, 1.6659],
        [1.5643, 1.5657, 1.5686, 1.5823, 1.6029, 1.6274],
        [1.5416, 1.5422, 1.544, 1.5528, 1.5678, 1.5879],
    ],
    [
        [1.7103, 1.7103, 1.7103, 1.7098, 1.7088, 1.7076],
        [1.7092, 1.7095, 1.7091, 1.7075, 1.705, 1.7014],
        [1.7071, 1.7068, 1.7063, 1.7034, 1.699, 1.6933],
        [1.7035, 1.7034, 1.7021, 1.6988, 1.694, 1.6885],
        [1.6974, 1.697, 1.6963, 1.6931, 1.6894, 1.6855],
        [1.6872, 1.6872, 1.687, 1.6863, 1.6852, 1.6838],
        [1.6697, 1.6702, 1.6713, 1.6754, 1.6799, 1.6829],
        [1.6541, 1.6547, 1.6571, 1.6651, 1.6739, 1.681],
        [1.6285, 1.6298, 1.6336, 1.6463, 1.6616, 1.6748],
        [1.5959, 1.5974, 1.6013, 1.6171, 1.6381, 1.6583],
        [1.5588, 1.5598, 1.5634, 1.577, 1.5982, 1.6226],
        [1.5343, 1.5349, 1.5369, 1.5461, 1.5618, 1.5829],
    ],
    [
        [1.6549, 1.6552, 1.6569, 1.6613, 1.668, 1.6753],
        [1.6783, 1.6787, 1.6796, 1.6834, 1.6844, 1.6809],
        [1.6863, 1.6861, 1.6852, 1.6829, 1.6791, 1.6737],
        [1.6843, 1.6842, 1.6834, 1.6801, 1.6747, 1.6692],
        [1.6806, 1.6803, 1.6793, 1.6754, 1.6708, 1.6657],
        [1.6736, 1.6734, 1.6727, 1.6701, 1.6673, 1.6641],
        [1.6601, 1.6603, 1.6604, 1.662, 1.6629, 1.6638],
        [1.6462, 1.6468, 1.6486, 1.6537, 1.6591, 1.6636],
        [1.623, 1.624, 1.6273, 1.6376, 1.65, 1.6601],
        [1.5912, 1.5924, 1.5966, 1.611, 1.6301, 1.648],
        [1.5527, 1.5537, 1.5572, 1.5716, 1.5926, 1.6166],
        [1.5264, 1.5272, 1.5296, 1.5392, 1.5559, 1.5777],
    ],
    [
        [1.573, 1.5737, 1.5758, 1.5835, 1.5944, 1.6075],
        [1.6102, 1.611, 1.6127, 1.6198, 1.6288, 1.6372],
        [1.6442, 1.6446, 1.6461, 1.6488, 1.6524, 1.6497],
        [1.6597, 1.6593, 1.6588, 1.6559, 1.6517, 1.6454],
        [1.6581, 1.6578, 1.657, 1.6534, 1.6482, 1.642],
        [1.6544, 1.6542, 1.6531, 1.6498, 1.645, 1.6406],
        [1.6452, 1.6451, 1.645, 1.6441, 1.6425, 1.641],
        [1.635, 1.6352, 1.636, 1.6382, 1.64, 1.6418],
        [1.6152, 1.6159, 1.6183, 1.626, 1.6344, 1.6413],
        [1.5856, 1.5865, 1.5903, 1.6029, 1.6194, 1.6342],
        [1.5465, 1.5477, 1.5516, 1.5651, 1.5861, 1.6084],
        [1.5185, 1.5192, 1.522, 1.5319, 1.5495, 1.5715],
    ],
    [
        [1.4608, 1.4614, 1.4643, 1.4749, 1.491, 1.5112],
        [1.5128, 1.5135, 1.5171, 1.5291, 1.5453, 1.562],
        [1.5667, 1.5674, 1.5701, 1.578, 1.5867, 1.5939],
        [1.5994, 1.5999, 1.6013, 1.6052, 1.6078, 1.6086],
        [1.6254, 1.6253, 1.6255, 1.625, 1.62, 1.614],
        [1.6282, 1.6277, 1.6268, 1.6236, 1.6181, 1.6126],
        [1.6242, 1.6236, 1.6229, 1.6204, 1.6167, 1.613],
        [1.6177, 1.6176, 1.6174, 1.6168, 1.616, 1.6148],
        [1.6032, 1.6036, 1.6051, 1.6091, 1.6134, 1.617],
        [1.5778, 1.5788, 1.5817, 1.5916, 1.6042, 1.6148],
        [1.54, 1.5414, 1.5448, 1.5581, 1.5772, 1.5972],
        [1.5106, 1.512, 1.5143, 1.5251, 1.5428, 1.5646],
    ],
    [
        [1.3189, 1.3201, 1.3227, 1.3344, 1.3531, 1.3782],
        [1.3788, 1.3803, 1.3845, 1.4009, 1.4249, 1.4529],
        [1.4531, 1.4547, 1.4586, 1.4731, 1.4926, 1.5098],
        [1.5052, 1.5063, 1.5092, 1.5187, 1.5299, 1.5381],
        [1.5499, 1.5503, 1.5513, 1.5551, 1.5584, 1.5593],
        [1.5804, 1.5804, 1.5806, 1.5797, 1.5779, 1.5743],
        [1.5937, 1.5933, 1.5925, 1.589, 1.5816, 1.5723],
        [1.592, 1.5918, 1.5908, 1.5883, 1.5846, 1.5733],
        [1.5843, 1.5843, 1.5845, 1.5852, 1.5858, 1.5771],
        [1.566, 1.5667, 1.5685, 1.5749, 1.5825, 1.5825],
        [1.533, 1.534, 1.5369, 1.5486, 1.5646, 1.5792],
        [1.5036, 1.5044, 1.5073, 1.5175, 1.5349, 1.5549],
    ],
    [
        [1.161, 1.1617, 1.1641, 1.1737, 1.1896, 1.2132],
        [1.2143, 1.2155, 1.2198, 1.2363, 1.2628, 1.2978],
        [1.2948, 1.2967, 1.302, 1.3223, 1.3519, 1.3843],
        [1.3639, 1.3657, 1.3707, 1.3889, 1.4122, 1.4345],
        [1.4331, 1.4342, 1.4376, 1.4496, 1.4629, 1.4739],
        [1.4842, 1.4847, 1.4866, 1.4914, 1.4956, 1.4975],
        [1.5183, 1.5179, 1.5175, 1.5145, 1.5094, 1.5017],
        [1.5358, 1.5356, 1.5341, 1.5278, 1.5185, 1.5067],
        [1.5511, 1.5509, 1.5489, 1.5418, 1.5301, 1.5157],
        [1.5458, 1.5462, 1.5469, 1.549, 1.5415, 1.5293],
        [1.5223, 1.5233, 1.5256, 1.5342, 1.5443, 1.5407],
        [1.4956, 1.4965, 1.4991, 1.5088, 1.5238, 1.5338],
    ],
    [
        [0.9991, 0.9994, 1.0011, 1.0068, 1.0171, 1.0329],
        [1.0367, 1.0377, 1.0407, 1.0518, 1.0715, 1.101],
        [1.1022, 1.1036, 1.1083, 1.1261, 1.1559, 1.1957],
        [1.1696, 1.1717, 1.177, 1.1985, 1.231, 1.2699],
        [1.2527, 1.2546, 1.2603, 1.2805, 1.309, 1.338],
        [1.3151, 1.3166, 1.3215, 1.3386, 1.3597, 1.378],
        [1.3862, 1.3867, 1.3887, 1.3935, 1.3978, 1.3987],
        [1.4278, 1.4272, 1.4269, 1.4253, 1.421, 1.4127],
        [1.4688, 1.4679, 1.4665, 1.4591, 1.4475, 1.4324],
        [1.4964, 1.4958, 1.4939, 1.4862, 1.4735, 1.457],
        [1.5033, 1.5034, 1.5044, 1.5014, 1.4952, 1.4845],
        [1.4851, 1.4857, 1.4877, 1.4952, 1.498, 1.4966],
    ],
    [
        [0.8597, 0.8599, 0.8609, 0.8646, 0.8714, 0.8805],
        [0.8854, 0.8859, 0.8874, 0.8934, 0.9028, 0.9156],
        [0.9252, 0.9258, 0.9278, 0.9346, 0.9464, 0.9608],
        [0.9509, 0.9516, 0.954, 0.9625, 0.9766, 1.0171],
        [0.9778, 0.9784, 0.9801, 0.987, 1.0142, 1.0656],
        [1.0235, 1.025, 1.0291, 1.047, 1.0793, 1.124],
        [1.1217, 1.1231, 1.1269, 1.1432, 1.1681, 1.1966],
        [1.1985, 1.1994, 1.2024, 1.214, 1.2291, 1.2432],
        [1.2976, 1.2978, 1.2986, 1.3005, 1.3007, 1.2969],
        [1.3837, 1.3834, 1.3815, 1.3751, 1.3635, 1.3476],
        [1.4379, 1.4373, 1.4358, 1.4283, 1.4156, 1.3985],
        [1.4543, 1.454, 1.4533, 1.4501, 1.444, 1.4335],
    ],
    [
        [0.6874, 0.6878, 0.689, 0.6933, 0.7005, 0.7108],
        [0.7157, 0.7165, 0.7183, 0.7251, 0.7364, 0.7513],
        [0.7607, 0.7615, 0.7638, 0.7726, 0.7863, 0.8045],
        [0.7947, 0.7957, 0.7986, 0.8102, 0.8289, 0.8511],
        [0.826, 0.8265, 0.829, 0.8385, 0.8537, 0.8737],
        [0.8685, 0.8691, 0.8708, 0.8777, 0.8888, 0.9034],
        [0.9304, 0.9307, 0.932, 0.9352, 0.9409, 0.9485],
        [0.9798, 0.9799, 0.9799, 0.9812, 0.9832, 0.9859],
        [1.0512, 1.0511, 1.0504, 1.0484, 1.046, 1.0429],
        [1.1355, 1.1354, 1.1341, 1.1297, 1.1229, 1.1146],
        [1.2297, 1.2291, 1.2273, 1.221, 1.2115, 1.199],
        [1.2957, 1.2952, 1.2936, 1.2871, 1.2761, 1.2626],
    ],
];

macro_rules! band_core {
    ($on:literal, $kind:literal, $freq:literal, $gain:literal, $q:literal, $default:literal) => {
        [
            ParamInfo { name: $on, min: 0.0, max: 1.0, default: 0.0 },
            ParamInfo { name: $kind, min: 0.0, max: 8.0, default: 0.0 },
            ParamInfo { name: $freq, min: 20.0, max: 20_000.0, default: $default },
            ParamInfo { name: $gain, min: -24.0, max: 24.0, default: 0.0 },
            ParamInfo { name: $q, min: 0.1, max: 20.0, default: 1.0 },
        ]
    };
}

macro_rules! band_extras {
    ($slope:literal, $law:literal, $place:literal) => {
        [
            ParamInfo { name: $slope, min: 6.0, max: 48.0, default: 12.0 },
            ParamInfo { name: $law, min: 0.0, max: 4.0, default: 0.0 },
            ParamInfo { name: $place, min: 0.0, max: 4.0, default: 0.0 },
        ]
    };
}

const B1: [ParamInfo; CORE] = band_core!("b1_on", "b1_type", "b1_freq_hz", "b1_gain_db", "b1_q", 100.0);
const B2: [ParamInfo; CORE] = band_core!("b2_on", "b2_type", "b2_freq_hz", "b2_gain_db", "b2_q", 500.0);
const B3: [ParamInfo; CORE] = band_core!("b3_on", "b3_type", "b3_freq_hz", "b3_gain_db", "b3_q", 2500.0);
const B4: [ParamInfo; CORE] = band_core!("b4_on", "b4_type", "b4_freq_hz", "b4_gain_db", "b4_q", 8000.0);
const B5: [ParamInfo; CORE] = band_core!("b5_on", "b5_type", "b5_freq_hz", "b5_gain_db", "b5_q", 1000.0);
const B6: [ParamInfo; CORE] = band_core!("b6_on", "b6_type", "b6_freq_hz", "b6_gain_db", "b6_q", 12_000.0);
const X1: [ParamInfo; EXTRA] = band_extras!("b1_slope", "b1_qlaw", "b1_place");
const X2: [ParamInfo; EXTRA] = band_extras!("b2_slope", "b2_qlaw", "b2_place");
const X3: [ParamInfo; EXTRA] = band_extras!("b3_slope", "b3_qlaw", "b3_place");
const X4: [ParamInfo; EXTRA] = band_extras!("b4_slope", "b4_qlaw", "b4_place");
const X5: [ParamInfo; EXTRA] = band_extras!("b5_slope", "b5_qlaw", "b5_place");
const X6: [ParamInfo; EXTRA] = band_extras!("b6_slope", "b6_qlaw", "b6_place");
static PARAMS: [ParamInfo; PARAM_COUNT] = [
    B1[0], B1[1], B1[2], B1[3], B1[4],
    B2[0], B2[1], B2[2], B2[3], B2[4],
    B3[0], B3[1], B3[2], B3[3], B3[4],
    B4[0], B4[1], B4[2], B4[3], B4[4],
    ParamInfo { name: "output_db", min: -24.0, max: 24.0, default: 0.0 },
    B5[0], B5[1], B5[2], B5[3], B5[4],
    B6[0], B6[1], B6[2], B6[3], B6[4],
    X1[0], X1[1], X1[2],
    X2[0], X2[1], X2[2],
    X3[0], X3[1], X3[2],
    X4[0], X4[1], X4[2],
    X5[0], X5[1], X5[2],
    X6[0], X6[1], X6[2],
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    On,
    Kind,
    Freq,
    Gain,
    Q,
    Slope,
    Law,
    Place,
}

const CORE_FIELDS: [Field; CORE] = [Field::On, Field::Kind, Field::Freq, Field::Gain, Field::Q];
const EXTRA_FIELDS: [Field; EXTRA] = [Field::Slope, Field::Law, Field::Place];

/// The band (0-based) and field of a param index; None for output_db and out of range.
fn locate(index: usize) -> Option<(usize, Field)> {
    if index < OUTPUT {
        Some((index / CORE, CORE_FIELDS[index % CORE]))
    } else if (LATE_CORE..EXTRAS).contains(&index) {
        let i = index - LATE_CORE;
        Some((4 + i / CORE, CORE_FIELDS[i % CORE]))
    } else if (EXTRAS..PARAM_COUNT).contains(&index) {
        let i = index - EXTRAS;
        Some((i / EXTRA, EXTRA_FIELDS[i % EXTRA]))
    } else {
        None
    }
}

/// The param index of a band's field.
fn param_index(band: usize, field: Field) -> usize {
    let core = |offset: usize| if band < 4 { band * CORE + offset } else { LATE_CORE + (band - 4) * CORE + offset };
    match field {
        Field::On => core(0),
        Field::Kind => core(1),
        Field::Freq => core(2),
        Field::Gain => core(3),
        Field::Q => core(4),
        Field::Slope => EXTRAS + band * EXTRA,
        Field::Law => EXTRAS + band * EXTRA + 1,
        Field::Place => EXTRAS + band * EXTRA + 2,
    }
}


/// The design of one band: [b0, b1, b2, a1, a2] normalised to a0 = 1, for types 0 bell, 1 low shelf, 2 high shelf,
/// 3 notch, 6 band pass, 7 tilt and 8 all pass; None for 4 and 5 (cascades, not biquads) or when no stable design
/// exists. q is the effective Q (after the Q law). Audio-safe (libm: call it once per segment, not per sample).
pub fn design_band(band_type: u32, sample_rate: f64, freq_hz: f64, gain_db: f64, q: f64) -> Option<[f64; 5]> {
    designed(&Prep::new(band_type, sample_rate, freq_hz, q), band_type, gain_db).map(|(c, _)| c)
}

/// The terms of a design that depend only on the type, rate, frequency and Q: computed (libm) once per change of those,
/// so a gain move costs no tan, sin or ln.
#[derive(Clone, Copy, Debug)]
enum Prep {
    /// The cut types: no biquad.
    None,
    Bell(Blt),
    /// The band pass at 0 dB, scaled by its gain.
    Scaled(Option<[f64; 5]>),
    Shelf(ShelfTerms),
    /// The pivot as wn = f0 / (fs / 2) and its position on the ln TILT_WN axis.
    Tilt { wn: f64, at: (usize, f64) },
    /// Notch and all pass: the whole design.
    Fixed(Option<[f64; 5]>),
}

/// Vaneev's terms: tan^2(pi fp), tan^2(pi fb), (fp^2 - fb^2) / (fb (0.25 - fp^2)) (r is that over rs), and the bell's
/// skew table position on wn and ln Q.
#[derive(Clone, Copy, Debug)]
struct Blt {
    xp: f64,
    xb: f64,
    spread: f64,
    wn: (usize, f64),
    lq: (usize, f64),
}

/// The shelf's terms: f0 / (fs / 2), the clamped design Q, sin^2(pi f / 2) and x = f / fc of the two match points, x
/// at Nyquist, and 4 (1 / Q^2 - 2) / (pi fc)^2 (delta over A - 1 / A).
#[derive(Clone, Copy, Debug)]
struct ShelfTerms {
    fc: f64,
    q: f64,
    phis: [f64; 2],
    x: [f64; 3],
    delta: f64,
}

impl Prep {
    fn new(band_type: u32, sample_rate: f64, freq_hz: f64, q: f64) -> Self {
        let f0 = freq_hz.min(filters::MAX_FREQ_SHARE * sample_rate);
        match band_type {
            BELL => Self::Bell(Blt::new(f0 / sample_rate, q, true)),
            NOTCH => Self::Fixed(vaneev(&Blt::new(f0 / sample_rate, q, false), NOMINAL_RS, Family::Notch)),
            BAND_PASS => {
                let (blt, ln) = (Blt::new(f0 / sample_rate, q, false), ln_tables());
                let rs = band_pass_skew(axis_position(&ln.bp_wn, (2.0 * f0 / sample_rate).ln()), axis_position(&ln.bp_q, q.ln()));
                Self::Scaled(
                    vaneev(&blt, rs, Family::BandPass)
                        .filter(|c| realisable(c, false))
                        .or_else(|| vaneev(&blt, NOMINAL_RS, Family::BandPass)),
                )
            }
            LOW_SHELF | HIGH_SHELF => {
                let (fc, q) = (f0 / (sample_rate / 2.0), q.clamp(SHELF_Q_MIN, SHELF_Q_MAX));
                let points = [fc / (0.160 + 1.543 * fc * fc).sqrt(), fc / (0.947 + 3.806 * fc * fc).sqrt()];
                Self::Shelf(ShelfTerms {
                    fc,
                    q,
                    phis: points.map(|f| (PI * f / 2.0).sin().powi(2)),
                    x: [points[0] / fc, points[1] / fc, 1.0 / fc],
                    delta: 4.0 * (1.0 / (q * q) - 2.0) / (PI * fc).powi(2),
                })
            }
            TILT => {
                let wn = f0.clamp(TILT_MIN_HZ, TILT_MAX_HZ.min(filters::MAX_FREQ_SHARE * sample_rate)) / (sample_rate / 2.0);
                Self::Tilt { wn, at: axis_position(&ln_tables().tilt_wn, wn.ln()) }
            }
            ALL_PASS => Self::Fixed(Some(design_all_pass(2.0 * PI * f0 / sample_rate, q))),
            _ => Self::None,
        }
    }
}

impl Blt {
    /// fp = f0 / fs. Fb = Fp (sqrt(1 + u^2) - u) with u = 1 / (2Q) (Vaneev's Fp 2^(-bw / 2), bw = 2 asinh(u) / ln 2),
    /// written as Fp / (sqrt(1 + u^2) + u), free of cancellation. The table position only for a bell.
    fn new(fp: f64, q: f64, table: bool) -> Self {
        let fp = fp.clamp(1e-9, 0.499_999_9);
        let u = 1.0 / (2.0 * q);
        let fb = fp / ((1.0 + u * u).sqrt() + u);
        let fp2 = fp * fp;
        let (wn, lq) = if table { (axis_position(&RS_WN, 2.0 * fp), axis_position(&RS_LN_Q, q.ln())) } else { ((0, 0.0), (0, 0.0)) };
        Self {
            xp: (PI * fp).tan().powi(2),
            xb: (PI * fb).tan().powi(2),
            spread: (fp2 - fb * fb) / (fb * (0.25 - fp2)),
            wn,
            lq,
        }
    }
}

/// 10^(db / 20) by exp (cheaper than powf).
fn db_gain(db: f64) -> f64 {
    (db * (LN_10 / 20.0)).exp()
}

/// The design at a gain from its prepared terms, and whether a shelf used the bilinear cookbook fallback.
fn designed(prep: &Prep, band_type: u32, gain_db: f64) -> Option<([f64; 5], bool)> {
    let c = match prep {
        Prep::None => None,
        Prep::Bell(blt) => design_bell(blt, gain_db),
        Prep::Scaled(c) => {
            let [b0, b1, b2, a1, a2] = (*c)?;
            let gain = db_gain(gain_db);
            Some([b0 * gain, b1 * gain, b2 * gain, a1, a2])
        }
        Prep::Shelf(terms) => return design_shelf(band_type, terms, gain_db),
        Prep::Tilt { wn, at } => design_tilt(*wn, *at, gain_db),
        Prep::Fixed(c) => *c,
    };
    c.map(|c| (c, false))
}

/// The SVF coefficients of a design, and whether a shelf fell back. A bell, shelf or tilt at 0 dB (below IDENTITY_DB)
/// keeps the band's own poles with unity mix: g and k are the limit of its design as the gain goes to 0 (Richardson
/// from LIMIT_DB and 2 x LIMIT_DB), so the state stays valid when the gain returns (dsp/CONTRACT.md, fix wave).
fn svf_design(prep: &Prep, band_type: u32, gain_db: f64) -> Option<([f64; 5], bool)> {
    let flat = matches!(band_type, BELL | LOW_SHELF | HIGH_SHELF | TILT) && !(gain_db.abs() >= IDENTITY_DB);
    if !flat {
        return designed(prep, band_type, gain_db).map(|(c, fallback)| (svf_coefficients(c), fallback));
    }
    let (near, near_fallback) = designed(prep, band_type, LIMIT_DB)?;
    let (far, far_fallback) = designed(prep, band_type, 2.0 * LIMIT_DB)?;
    let (near, far) = (svf_coefficients(near), svf_coefficients(far));
    Some(([2.0 * near[0] - far[0], 2.0 * near[1] - far[1], 1.0, 0.0, 0.0], near_fallback || far_fallback))
}

const IDENTITY: [f64; 5] = [1.0, 0.0, 0.0, 0.0, 0.0];

/// b and a swapped, divided by the new b0: the exact inverse of a minimum-phase design.
fn invert(c: [f64; 5]) -> [f64; 5] {
    [1.0 / c[0], c[3] / c[0], c[4] / c[0], c[1] / c[0], c[2] / c[0]]
}

/// Strictly inside the unit circle: the roots of 1 + c1 z^-1 + c2 z^-2.
fn inside(c1: f64, c2: f64) -> bool {
    c2.abs() < 1.0 && c1.abs() < 1.0 + c2
}

/// Finite, poles strictly inside and, when zeros is true, zeros strictly inside too.
fn realisable(c: &[f64; 5], zeros: bool) -> bool {
    c.iter().all(|v| v.is_finite())
        && inside(c[3], c[4])
        && (!zeros || (c[0] != 0.0 && inside(c[1] / c[0], c[2] / c[0])))
}

#[derive(Clone, Copy)]
enum Family {
    /// A bell boost of linear gain G.
    Peak(f64),
    BandPass,
    Notch,
}

/// Vaneev's BLT-domain design from its prepared terms; rs is the Nyquist skew.
fn vaneev(blt: &Blt, rs: f64, family: Family) -> Option<[f64; 5]> {
    let r = blt.spread / rs;
    let y = r * r;
    let (xp, xb) = (blt.xp, blt.xb);
    let (v2, gn, gb, gp, dc) = match family {
        Family::Peak(g) => {
            let v2 = g / (g + y);
            (v2, (1.0 + g * y) * v2, g, g * g, true)
        }
        Family::BandPass => {
            let v2 = 1.0 / (1.0 + y);
            (v2, y * v2, 0.5, 1.0, false)
        }
        Family::Notch => {
            let v2 = 1.0 / (1.0 + y);
            (v2, v2, 0.5, 0.0, true)
        }
    };
    let w = xp * v2.sqrt();
    let g0w = if dc { w } else { 0.0 };
    let gn = gn.sqrt();
    let r1 = (gp * (w - xp).powi(2) - (g0w - gn * xp).powi(2)) / xp;
    let r2 = (gb * (w - xb).powi(2) - (g0w - gn * xb).powi(2)) / xb;
    let big_a2 = (r1 - r2) / (gb - gp);
    let big_b2 = r2 + gb * big_a2;
    // A notch's zeros sit on the unit circle: its B2 is 0 by construction (rounding may leave it just below).
    let big_b2 = if matches!(family, Family::Notch) { big_b2.max(0.0) } else { big_b2 };
    let zeros_ok = big_b2 > 0.0 || matches!(family, Family::Notch);
    if !(big_a2 > 0.0 && big_b2 >= 0.0 && zeros_ok) {
        return None;
    }
    let (a, b) = (big_a2.sqrt(), big_b2.sqrt());
    let a0 = 1.0 + w + a;
    let c = [(gn + g0w + b) / a0, 2.0 * (g0w - gn) / a0, (gn + g0w - b) / a0, 2.0 * (w - 1.0) / a0, (1.0 + w - a) / a0];
    c.iter().all(|v| v.is_finite()).then_some(c)
}

/// The lower node and the fraction to the next one of v on an ascending axis, v clamped to the axis.
fn axis_position(axis: &[f64], v: f64) -> (usize, f64) {
    let last = axis.len() - 1;
    let v = v.clamp(axis[0], axis[last]);
    let mut i = 0;
    while i + 1 < last && axis[i + 1] <= v {
        i += 1;
    }
    let (lo, hi) = (axis[i], axis[i + 1]);
    (i, ((v - lo) / (hi - lo)).clamp(0.0, 1.0))
}

/// rs(wn, Q, |g|): trilinear in the table (Q in ln Q) from the prepared wn and ln Q positions, each coordinate clamped
/// to its axis.
fn bell_skew(wn: (usize, f64), lq: (usize, f64), gain_db: f64) -> f64 {
    let ((i, ti), (j, tj)) = (wn, lq);
    let (k, tk) = axis_position(&RS_GAIN_DB, gain_db);
    let mut rs = 0.0;
    for (di, wi) in [(0, 1.0 - ti), (1, ti)] {
        for (dj, wj) in [(0, 1.0 - tj), (1, tj)] {
            for (dk, wk) in [(0, 1.0 - tk), (1, tk)] {
                rs += wi * wj * wk * RS[i + di][j + dj][k + dk];
            }
        }
    }
    rs
}

/// ln of the tables' geometric axes and of the tilt's nodes (the tables interpolate in ln): computed (libm) once, on
/// first use; Eq::new makes that first use, so a design on the audio thread finds them ready.
struct LnTables {
    tilt_wn: [f64; TILT_WN.len()],
    tilt_nodes: [[[f64; 4]; TILT_GAIN_DB.len()]; TILT_WN.len()],
    bp_wn: [f64; BP_WN.len()],
    bp_q: [f64; BP_Q.len()],
}

fn ln_tables() -> &'static LnTables {
    static TABLES: OnceLock<LnTables> = OnceLock::new();
    TABLES.get_or_init(|| LnTables {
        tilt_wn: TILT_WN.map(f64::ln),
        tilt_nodes: TILT_NODES.map(|row| row.map(|nodes| nodes.map(f64::ln))),
        bp_wn: BP_WN.map(f64::ln),
        bp_q: BP_Q.map(f64::ln),
    })
}

/// The band pass's rs(wn, Q): bilinear in the table from the wn and Q positions (both in ln), each clamped to its axis.
fn band_pass_skew((i, ti): (usize, f64), (j, tj): (usize, f64)) -> f64 {
    (1.0 - ti) * (1.0 - tj) * BP_RS[i][j] + ti * (1.0 - tj) * BP_RS[i + 1][j] + (1.0 - ti) * tj * BP_RS[i][j + 1] + ti * tj * BP_RS[i + 1][j + 1]
}

/// Designed as the boost and inverted for a cut, so +g then -g nulls.
fn design_bell(blt: &Blt, gain_db: f64) -> Option<[f64; 5]> {
    let magnitude = gain_db.abs();
    if !(magnitude >= IDENTITY_DB) {
        return Some(IDENTITY);
    }
    let g = db_gain(magnitude);
    let rs = bell_skew(blt.wn, blt.lq, magnitude);
    let boost = vaneev(blt, rs, Family::Peak(g))
        .filter(|c| realisable(c, true))
        .or_else(|| vaneev(blt, NOMINAL_RS, Family::Peak(g)).filter(|c| realisable(c, true)))?;
    Some(if gain_db < 0.0 { invert(boost) } else { boost })
}

/// The matched high-shelf boost HS+: DC 1, high-frequency gain a^2 = 10^(|g| / 20), the largest Nyquist skew in
/// [0.5, 1] that gives a realisable design (1 when it does, else a scan down in steps of 1/32 and a bisection of
/// SHELF_BISECTIONS steps above the first realisable skew); when none is, the bilinear cookbook shelf (true: the fallback
/// was used).
fn high_shelf_boost(terms: &ShelfTerms, a: f64) -> Option<([f64; 5], bool)> {
    let (q, root) = (terms.q, a.sqrt());
    let h = |x: f64| {
        let top = (a - a * a * x * x).powi(2) + (a * root * x / q).powi(2);
        let bottom = (a - x * x).powi(2) + (root * x / q).powi(2);
        top / bottom
    };
    let delta = (a - 1.0 / a) * terms.delta;
    let phis = terms.phis;
    let hs = [h(terms.x[0]), h(terms.x[1])];
    let nyquist = h(terms.x[2]);
    let solve = |skew: f64| {
        let hny = nyquist * skew;
        let row = |i: usize| {
            let (p, hi) = (phis[i], hs[i]);
            ([p * (1.0 - p) * (hi - 1.0), p * p * (hi - hny)], (1.0 - p) * (1.0 - hi) + delta * p * (1.0 - p))
        };
        let ((m0, r0), (m1, r1)) = (row(0), row(1));
        let det = m0[0] * m1[1] - m0[1] * m1[0];
        let alpha1 = (r0 * m1[1] - m0[1] * r1) / det;
        let alpha2 = (m0[0] * r1 - r0 * m1[0]) / det;
        let (beta1, beta2) = (alpha1 + delta, hny * alpha2);
        factor(alpha2, (alpha1 - alpha2) / 4.0, beta2, (beta1 - beta2) / 4.0).filter(|c| realisable(c, true))
    };
    if let Some(c) = solve(1.0) {
        return Some((c, false));
    }
    // The realisable skews can be an interval holding neither 0.5 nor 1: scan down in steps of 1/32 to the first realisable
    // skew, then bisect between it and the unrealisable one above it.
    let scanned = (1..=SHELF_SCAN_STEPS).find_map(|k| {
        let skew = 1.0 - k as f64 / SHELF_SCAN_STEPS as f64 * 0.5;
        solve(skew).map(|c| (skew, c))
    });
    if let Some((first, mut best)) = scanned {
        let (mut lo, mut hi) = (first, first + 0.5 / SHELF_SCAN_STEPS as f64);
        for _ in 0..SHELF_BISECTIONS {
            let mid = 0.5 * (lo + hi);
            match solve(mid) {
                Some(c) => (lo, best) = (mid, c),
                None => hi = mid,
            }
        }
        return Some((best, false));
    }
    let c = cookbook_high_shelf_boost(PI * terms.fc, a, q);
    realisable(&c, true).then_some((c, true))
}

/// RBJ's bilinear cookbook high shelf (prewarped at w0), A = 10^(|g| / 40): minimum phase for Q <= 0.7071.
fn cookbook_high_shelf_boost(w0: f64, a: f64, q: f64) -> [f64; 5] {
    let (cos, alpha) = (w0.cos(), w0.sin() / (2.0 * q));
    let edge = 2.0 * a.sqrt() * alpha;
    let a0 = (a + 1.0) - (a - 1.0) * cos + edge;
    [
        a * ((a + 1.0) + (a - 1.0) * cos + edge) / a0,
        -2.0 * a * ((a - 1.0) + (a + 1.0) * cos) / a0,
        a * ((a + 1.0) + (a - 1.0) * cos - edge) / a0,
        2.0 * ((a - 1.0) - (a + 1.0) * cos) / a0,
        ((a + 1.0) - (a - 1.0) * cos - edge) / a0,
    ]
}

/// Vicanek's spectral factorisation of |H|^2 = (B0 + B1 ... ) / (A0 + A1 ...) with A0 = B0 = 1.
fn factor(big_a1: f64, big_a2: f64, big_b1: f64, big_b2: f64) -> Option<[f64; 5]> {
    let side = |p1: f64, p2: f64| {
        if !(p1 >= 0.0) {
            return None;
        }
        let w = (1.0 + p1.sqrt()) / 2.0;
        let disc = w * w + p2;
        if !(disc >= 0.0) {
            return None;
        }
        let p0 = (w + disc.sqrt()) / 2.0;
        Some([p0, (1.0 - p1.sqrt()) / 2.0, -p2 / (4.0 * p0)])
    };
    let (a, b) = (side(big_a1, big_a2)?, side(big_b1, big_b2)?);
    Some([b[0] / a[0], b[1] / a[0], b[2] / a[0], a[1] / a[0], a[2] / a[0]])
}

/// Only the high-shelf boost is designed; the rest follow exactly: a high-shelf cut is its inverse, a low-shelf boost
/// is G x invert(HS+) and a low-shelf cut (1 / G) x HS+ (LS_g = 10^(g/20) x HS_(-g)). A = 10^(|g| / 40) once, G = A^2.
fn design_shelf(band_type: u32, terms: &ShelfTerms, gain_db: f64) -> Option<([f64; 5], bool)> {
    let magnitude = gain_db.abs();
    if !(magnitude >= IDENTITY_DB) {
        return Some((IDENTITY, false));
    }
    let a = db_gain(magnitude / 2.0);
    let (boost, fallback) = high_shelf_boost(terms, a)?;
    let g = a * a;
    let scale = |c: [f64; 5], s: f64| [c[0] * s, c[1] * s, c[2] * s, c[3], c[4]];
    let c = match (band_type, gain_db > 0.0) {
        (HIGH_SHELF, true) => boost,
        (HIGH_SHELF, false) => invert(boost),
        (_, true) => scale(invert(boost), g),
        (_, false) => scale(boost, 1.0 / g),
    };
    Some((c, fallback))
}

/// Second-order matched tilt: analog A (s + w0/A) / (s + A w0), A = 10^(|g|/40): -|g|/2 dB at DC, +|g|/2 dB at high
/// frequencies, 0 dB at the pivot (prepared as wn, clamped to its range). The boost is designed and inverted for a cut,
/// so +g then -g nulls. Design (eq-match SPEC 3.2, R1): 4 match frequencies nu_k from TILT_NODES (bilinear in ln wn
/// and |g|, ln nu interpolated, |g| clamped to the axis), phi_k = sin^2(pi nu_k / 2), h_k the analog |H|^2 there and
/// h0 = 1 / A^2 at DC; |H|^2 = (h0 + n1 phi + n2 phi^2) / (1 + d1 phi + d2 phi^2) through the 4 points, then factored.
/// libm per design: 5 exp and 4 sin (a gain or pivot change, not per sample).
fn design_tilt(wn: f64, (i, ti): (usize, f64), gain_db: f64) -> Option<[f64; 5]> {
    let magnitude = gain_db.abs();
    if !(magnitude >= IDENTITY_DB) {
        return Some(IDENTITY);
    }
    let a = db_gain(magnitude / 2.0);
    let (a2, h0) = (a * a, 1.0 / (a * a));
    let (k, tk) = axis_position(&TILT_GAIN_DB, magnitude);
    let ln = &ln_tables().tilt_nodes;
    let mut rows = [[0.0; 5]; 4];
    for (n, row) in rows.iter_mut().enumerate() {
        let ln_nu = (1.0 - ti) * (1.0 - tk) * ln[i][k][n]
            + ti * (1.0 - tk) * ln[i + 1][k][n]
            + (1.0 - ti) * tk * ln[i][k + 1][n]
            + ti * tk * ln[i + 1][k + 1][n];
        let nu = ln_nu.exp();
        let phi = (PI * nu / 2.0).sin().powi(2);
        let x2 = (nu / wn).powi(2);
        let h = a2 * (x2 + h0) / (x2 + a2);
        *row = [1.0, phi, -h, -h * phi, (h - h0) / phi];
    }
    let [n1, n2, d1, d2] = solve4(rows)?;
    // N / h0 and D both have DC 1; sqrt(h0) = 1 / A restores the numerator's scale.
    let c = factor(1.0 + d1 + d2, -d2 / 4.0, 1.0 + (n1 + n2) / h0, -n2 / (4.0 * h0))?;
    let boost = [c[0] / a, c[1] / a, c[2] / a, c[3], c[4]];
    if !realisable(&boost, true) {
        return None;
    }
    Some(if gain_db < 0.0 { invert(boost) } else { boost })
}

/// x of the 4 x 4 system whose rows are [m0, m1, m2, m3, r], by Gaussian elimination with partial pivoting; None when
/// it is singular or the solution is not finite.
fn solve4(mut m: [[f64; 5]; 4]) -> Option<[f64; 4]> {
    for col in 0..4 {
        let pivot = (col..4).max_by(|&x, &y| m[x][col].abs().total_cmp(&m[y][col].abs()))?;
        m.swap(col, pivot);
        let p = m[col][col];
        if !(p != 0.0) {
            return None;
        }
        for row in col + 1..4 {
            let f = m[row][col] / p;
            for j in col..5 {
                let v = m[col][j];
                m[row][j] -= f * v;
            }
        }
    }
    let mut x = [0.0; 4];
    for row in (0..4).rev() {
        let s = (row + 1..4).fold(m[row][4], |s, j| s - m[row][j] * x[j]);
        x[row] = s / m[row][row];
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

/// RBJ second-order all pass, exact -180 degrees at w0.
fn design_all_pass(w0: f64, q: f64) -> [f64; 5] {
    let alpha = w0.sin() / (2.0 * q);
    let (a1, a2) = (-2.0 * w0.cos() / (1.0 + alpha), (1.0 - alpha) / (1.0 + alpha));
    [a2, a1, 1.0, a1, a2]
}

/// The effective Q of a band: bells follow the Q law, other types use bn_q as is. The law's powers 0.5, 1 and 1.5 by
/// sqrt (no libm).
fn effective_q(band_type: u32, law: u32, gain_db: f64, q: f64) -> f64 {
    if band_type != BELL {
        return q;
    }
    let x = (gain_db.abs() + 3.0) / 15.0;
    let scale = match law {
        1 => x.sqrt(),
        2 => x,
        3 => x * x.sqrt(),
        4 if gain_db >= 0.0 => x,
        _ => return q,
    };
    (q * scale).clamp(Q_MIN, Q_MAX)
}

/// [g, k, m0, m1, m2] of the TPT state-variable form with the same transfer function as the stable biquad
/// [b0, b1, b2, a1, a2].
pub fn svf_coefficients(c: [f64; 5]) -> [f64; 5] {
    let [b0, b1, b2, a1, a2] = c;
    let n = 1.0 - a1 + a2;
    let g = ((1.0 + a1 + a2) / n).sqrt();
    let k = 2.0 * (1.0 - a2) / (g * n);
    let d = 4.0 / n;
    let m0 = (b0 - b1 + b2) / n;
    [g, k, m0, (b0 - b2 - m0 * (1.0 - a2)) * d / (2.0 * g), (b1 - m0 * a1) * d / (2.0 * g * g)]
}

/// Audio-safe. One sample through a TPT state-variable section of svf_coefficients' [g, k, m0, m1, m2], with
/// h = 1 / (1 + g (g + k)), g h and g^2 h precomputed: [h, g h, g g h, m0, m1, m2]; state is [ic1, ic2].
#[inline]
fn svf_fast(fast: &[f64; 6], state: &mut [f64; 2], x: f64) -> f64 {
    let [h, gh, ggh, m0, m1, m2] = *fast;
    let [ic1, ic2] = *state;
    let v3 = x - ic2;
    let v1 = h * ic1 + gh * v3;
    let v2 = ic2 + gh * ic1 + ggh * v3;
    *state = [2.0 * v1 - ic1, 2.0 * v2 - ic2];
    m0 * x + m1 * v1 + m2 * v2
}

/// Audio-safe. A block through a per-channel filter (channel 0 left or mid, 1 right or side) by the placement. On one
/// channel (right None) the channel is left and mid.
#[inline]
fn place_block(place: u32, left: &mut [f64], right: Option<&mut [f64]>, mut tick: impl FnMut(usize, f64) -> f64) {
    let Some(right) = right else {
        if !matches!(place, RIGHT | SIDE) {
            for x in left {
                *x = tick(0, *x);
            }
        }
        return;
    };
    match place {
        LEFT => left.iter_mut().for_each(|x| *x = tick(0, *x)),
        RIGHT => right.iter_mut().for_each(|x| *x = tick(1, *x)),
        MID | SIDE => {
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                let (m, s) = (0.5 * *l + 0.5 * *r, 0.5 * *l - 0.5 * *r);
                let (m, s) = if place == MID { (tick(0, m), s) } else { (m, tick(1, s)) };
                (*l, *r) = (m + s, m - s);
            }
        }
        _ => {
            for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                (*l, *r) = (tick(0, *l), tick(1, *r));
            }
        }
    }
}

/// What a slot runs: the band's discrete settings. An off band is Setup::OFF; slope counts only for the cut types, so
/// a change of it elsewhere starts no crossfade. The Q law is not a slot setting: a change moves Q_eff through the
/// design ramp (dsp/CONTRACT.md, fix wave after the verifier round).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Setup {
    on: bool,
    kind: u32,
    slope: u32,
    place: u32,
}

impl Setup {
    const OFF: Self = Self { on: false, kind: BELL, slope: 0, place: STEREO };

    fn is_cut(&self) -> bool {
        self.on && (self.kind == LOW_CUT || self.kind == HIGH_CUT)
    }

    fn is_biquad(&self) -> bool {
        self.on && !self.is_cut()
    }

    /// The same filter in another placement.
    fn moves_only(&self, other: &Setup) -> bool {
        self.on && other.on && self.kind == other.kind && self.slope == other.slope && self.place != other.place
    }
}

/// The SVF state of a filter moved from one placement to another (channel 0 left or mid, 1 right or side): each
/// signal the new placement filters gets the state the old one had for it, derived through the M/S encode (M = (L + R)
/// / 2, S = (L - R) / 2, L = M + S, R = M - S, linear in the state). A part the old placement did not filter counts as
/// 0; false when the new state needed one. On one channel (stereo false) the channel is left and mid.
fn carry_state(from: u32, to: u32, svf: [[f64; 2]; 2], stereo: bool) -> ([[f64; 2]; 2], bool) {
    let filters_channel = |place: u32| !matches!(place, RIGHT | SIDE);
    if !stereo {
        return if filters_channel(from) { ([svf[0], [0.0; 2]], true) } else { ([[0.0; 2]; 2], !filters_channel(to)) };
    }
    // The state of L, R, M and S under the old placement, None where it filtered no such signal.
    let (l, r, m, s) = match from {
        LEFT => (Some(svf[0]), None, None, None),
        RIGHT => (None, Some(svf[1]), None, None),
        MID => (None, None, Some(svf[0]), None),
        SIDE => (None, None, None, Some(svf[1])),
        _ => {
            let [sl, sr] = svf;
            (Some(sl), Some(sr), Some([0.5 * (sl[0] + sr[0]), 0.5 * (sl[1] + sr[1])]), Some([0.5 * (sl[0] - sr[0]), 0.5 * (sl[1] - sr[1])]))
        }
    };
    let mut exact = true;
    // A signal's own state, else wa a + wb b of two others.
    let mut get = |own: Option<[f64; 2]>, a: Option<[f64; 2]>, b: Option<[f64; 2]>, wa: f64, wb: f64| {
        if let Some(v) = own {
            return v;
        }
        exact &= a.is_some() && b.is_some();
        let (a, b) = (a.unwrap_or([0.0; 2]), b.unwrap_or([0.0; 2]));
        [wa * a[0] + wb * b[0], wa * a[1] + wb * b[1]]
    };
    let zero = [0.0; 2];
    let out = match to {
        LEFT => [get(l, m, s, 1.0, 1.0), zero],
        RIGHT => [zero, get(r, m, s, 1.0, -1.0)],
        MID => [get(m, l, r, 0.5, 0.5), zero],
        SIDE => [zero, get(s, l, r, 0.5, -0.5)],
        _ => [get(l, m, s, 1.0, 1.0), get(r, m, s, 1.0, -1.0)],
    };
    (out, exact)
}

/// A slot's prepared design terms and the type, rate, frequency and Q they were made for.
#[derive(Clone, Copy)]
struct Cache {
    key: (u32, f64, f64, f64),
    prep: Prep,
}

impl Cache {
    const EMPTY: Self = Self { key: (u32::MAX, 0.0, 0.0, 0.0), prep: Prep::None };

    /// The terms for these values, made again only when one of them changed.
    fn prep(&mut self, band_type: u32, sample_rate: f64, freq_hz: f64, q: f64) -> &Prep {
        let key = (band_type, sample_rate, freq_hz, q);
        if key != self.key {
            *self = Self { key, prep: Prep::new(band_type, sample_rate, freq_hz, q) };
        }
        &self.prep
    }
}

/// One band filter: a TPT state-variable section whose coefficients ramp linearly across a design span, or (types 4
/// and 5) a filters.rs Butterworth cascade; per channel state, routed by the placement.
#[derive(Clone, Copy)]
struct Slot {
    setup: Setup,
    coef: [f64; 5],
    step: [f64; 5],
    end: [f64; 5],
    /// coef as [h, g h, g g h, m0, m1, m2] (svf_fast).
    fast: [f64; 6],
    svf: [[f64; 2]; 2],
    shape: Shape,
    cut: Coefs,
    cascade: [filters::State; 2],
    cache: Cache,
}

impl Slot {
    fn new() -> Self {
        Self {
            setup: Setup::OFF,
            coef: [0.0; 5],
            step: [0.0; 5],
            end: [0.0; 5],
            fast: [0.0; 6],
            svf: [[0.0; 2]; 2],
            shape: Shape::EMPTY,
            cut: Coefs::default(),
            cascade: [filters::State::default(); 2],
            cache: Cache::EMPTY,
        }
    }

    fn set(&mut self, coef: [f64; 5]) {
        self.coef = coef;
        self.end = coef;
        self.step = [0.0; 5];
        self.refresh();
    }

    /// A linear ramp to end across one design span.
    fn aim(&mut self, end: [f64; 5]) {
        self.end = end;
        for i in 0..5 {
            self.step[i] = (end[i] - self.coef[i]) / SPAN as f64;
        }
    }

    fn land(&mut self) {
        self.set(self.end);
    }

    #[inline]
    fn refresh(&mut self) {
        let [g, k, m0, m1, m2] = self.coef;
        let h = 1.0 / (1.0 + g * (g + k));
        self.fast = [h, g * h, g * g * h, m0, m1, m2];
    }

    /// One frame along the ramp (a cut slot has none).
    #[inline]
    fn advance(&mut self) {
        if !self.setup.is_biquad() {
            return;
        }
        for i in 0..5 {
            self.coef[i] += self.step[i];
        }
        self.refresh();
    }

    #[inline]
    fn tick(&mut self, channel: usize, x: f64) -> f64 {
        if self.setup.is_cut() {
            filters::tick(&self.shape, &self.cut, &mut self.cascade[channel], x, self.setup.kind == LOW_CUT)
        } else {
            svf_fast(&self.fast, &mut self.svf[channel], x)
        }
    }

    /// One frame through the filter by its placement. On one channel (right None) the channel is left and mid.
    #[inline]
    fn process(&mut self, l: f64, r: Option<f64>) -> (f64, Option<f64>) {
        if !self.setup.on {
            return (l, r);
        }
        let Some(r) = r else {
            return match self.setup.place {
                RIGHT | SIDE => (l, None),
                _ => (self.tick(0, l), None),
            };
        };
        match self.setup.place {
            LEFT => (self.tick(0, l), Some(r)),
            RIGHT => (l, Some(self.tick(1, r))),
            MID => {
                let (m, s) = (0.5 * l + 0.5 * r, 0.5 * l - 0.5 * r);
                let m = self.tick(0, m);
                (m + s, Some(m - s))
            }
            SIDE => {
                let (m, s) = (0.5 * l + 0.5 * r, 0.5 * l - 0.5 * r);
                let s = self.tick(1, s);
                (m + s, Some(m - s))
            }
            _ => (self.tick(0, l), Some(self.tick(1, r))),
        }
    }

    /// A block with fixed coefficients: the tight loop, no per-sample bookkeeping.
    fn run_settled(&mut self, left: &mut [f64], right: Option<&mut [f64]>) {
        if self.setup.is_cut() {
            let (shape, cut, cascade, high) = (&self.shape, &self.cut, &mut self.cascade, self.setup.kind == LOW_CUT);
            place_block(self.setup.place, left, right, |ch, x| filters::tick(shape, cut, &mut cascade[ch], x, high));
        } else if self.setup.on {
            let (fast, svf) = (&self.fast, &mut self.svf);
            place_block(self.setup.place, left, right, |ch, x| svf_fast(fast, &mut svf[ch], x));
        }
    }

    /// A block while the coefficients ramp: one step and one h per frame.
    fn run_ramp(&mut self, left: &mut [f64], right: Option<&mut [f64]>) {
        match right {
            Some(right) => {
                for (l, r) in left.iter_mut().zip(right.iter_mut()) {
                    self.advance();
                    let (nl, nr) = self.process(*l, Some(*r));
                    (*l, *r) = (nl, nr.unwrap_or(*r));
                }
            }
            None => {
                for l in left.iter_mut() {
                    self.advance();
                    *l = self.process(*l, None).0;
                }
            }
        }
    }

    fn clear(&mut self) {
        self.svf = [[0.0; 2]; 2];
        self.cascade = [filters::State::default(); 2];
    }

    /// The state the setup runs is finite (an off slot has none).
    fn state_is_finite(&self) -> bool {
        if self.setup.is_cut() {
            self.cascade.iter().all(|s| s.is_finite())
        } else {
            !self.setup.on || self.svf.iter().flatten().all(|v| v.is_finite())
        }
    }
}

struct Band {
    on: f32,
    kind: f32,
    slope: f32,
    law: f32,
    place: f32,
    freq: Smoother,
    gain: Smoother,
    q: Smoother,
    /// The Q law the designs follow, the law Q_eff moves from after a change, and how far it has moved (0 to 1 across
    /// the design ramp; a Q-law change is not a slot change).
    law_now: u32,
    law_from: u32,
    blend: Smoother,
    /// The cut types' frequency path (g per sample), following bn_freq_hz.
    corner: Corner,
    /// The g of the corner's last sample.
    g: f64,
    sample_rate: u32,
    /// The audible filter, and the one being warmed or faded to.
    a: Slot,
    b: Slot,
    /// Samples left of the new cascade's warm start; the crossfade starts when it reaches 0.
    warm: u32,
    /// Segments left in the running design span (0: the coefficients are fixed).
    span: usize,
    fade: Crossfade,
    failures: u64,
    fallbacks: u64,
}

impl Band {
    fn new(band: usize) -> Self {
        let default = |field| PARAMS[param_index(band, field)].default;
        Self {
            on: default(Field::On),
            kind: default(Field::Kind),
            slope: default(Field::Slope),
            law: default(Field::Law),
            place: default(Field::Place),
            freq: Smoother::new(SmoothKind::Multiplicative, default(Field::Freq)),
            gain: Smoother::new(SmoothKind::Linear, default(Field::Gain)),
            q: Smoother::new(SmoothKind::Multiplicative, default(Field::Q)),
            law_now: default(Field::Law) as u32,
            law_from: default(Field::Law) as u32,
            blend: Smoother::new(SmoothKind::Linear, 1.0),
            corner: Corner::new(default(Field::Freq)),
            g: 0.0,
            sample_rate: 48_000,
            a: Slot::new(),
            b: Slot::new(),
            warm: 0,
            span: 0,
            fade: Crossfade::new(0),
            failures: 0,
            fallbacks: 0,
        }
    }

    fn prepare(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate;
        self.freq.prepare(sample_rate, RAMP_MS);
        self.gain.prepare(sample_rate, RAMP_MS);
        self.q.prepare(sample_rate, RAMP_MS);
        self.blend.prepare(sample_rate, RAMP_MS);
        self.corner.prepare(sample_rate);
    }

    fn fade_frames(&self) -> u32 {
        ((f64::from(self.sample_rate) * FADE_MS / 1000.0).round() as u32).max(1)
    }

    fn wanted(&self) -> Setup {
        if self.on < 0.5 {
            return Setup::OFF;
        }
        let kind = self.kind as u32;
        let cut = kind == LOW_CUT || kind == HIGH_CUT;
        Setup {
            on: true,
            kind,
            slope: if cut { self.slope as u32 } else { 0 },
            place: self.place as u32,
        }
    }

    fn transition(&self) -> bool {
        self.warm > 0 || self.fade.is_active()
    }

    /// The SVF coefficients of a biquad setup at the smoothed values, from the slot's prepared terms; None (and
    /// counted) when the design fails. A shelf's cookbook fallback is counted apart.
    fn design(&mut self, setup: Setup, cache: &mut Cache) -> Option<[f64; 5]> {
        let (gain, q) = (self.gain.current() as f64, self.q.current() as f64);
        let to = effective_q(setup.kind, self.law_now, gain, q);
        let q = if self.blend.is_settled() {
            to
        } else {
            let from = effective_q(setup.kind, self.law_from, gain, q);
            from + f64::from(self.blend.current()) * (to - from)
        };
        let prep = cache.prep(setup.kind, f64::from(self.sample_rate), self.freq.current() as f64, q);
        let c = svf_design(prep, setup.kind, gain);
        match c {
            None => self.failures += 1,
            Some((_, true)) => self.fallbacks += 1,
            Some((_, false)) => {}
        }
        c.map(|(c, _)| c)
    }

    /// The design of slot a (b false) or b at the current smoothed values.
    fn design_slot(&mut self, b: bool) -> Option<[f64; 5]> {
        let slot = if b { self.b } else { self.a };
        let mut cache = slot.cache;
        let c = self.design(slot.setup, &mut cache);
        if b {
            self.b.cache = cache;
        } else {
            self.a.cache = cache;
        }
        c
    }

    /// The slot set up for this setup at the current smoothed values (its state untouched). A cut slot starts the
    /// corner from the current frequency when no cut ran (the corner only runs for cuts; libm once).
    fn configure(&mut self, slot: Slot, setup: Setup) -> Slot {
        let mut slot = slot;
        slot.setup = setup;
        if setup.is_cut() {
            if !self.a.setup.is_cut() {
                self.corner.snap(self.freq.current());
                self.corner.set_hz(self.freq.target());
                self.g = filters::prewarp(f64::from(self.freq.current()), self.sample_rate);
            }
            slot.shape = filters::shape(setup.slope as f32, Alignment::Butterworth);
            // The corner's rate follows the larger order while the old cut slot still runs.
            let old = if self.a.setup.is_cut() { self.a.shape.order() } else { 0 };
            self.corner.set_order(slot.shape.order().max(old));
            slot.cut = filters::coefs(&slot.shape, self.g);
        } else if setup.is_biquad() {
            let mut cache = slot.cache;
            if let Some(coef) = self.design(setup, &mut cache) {
                slot.set(coef);
            }
            slot.cache = cache;
        }
        slot
    }

    /// The warm start of a new biquad slot from a cleared state: its slowest pole rings down 60 dB, clamp(round(6.9 Q /
    /// (pi f0) fs), WARM_MS, WARM_MAX_S) with that pole's Q and f0 (1 / k and g of the SVF design, as filters::warm_frames
    /// takes 1 / min(k) for the cut bands; a +12 dB bell's poles have about twice its bn_q). dsp/CONTRACT.md, fix wave
    /// after the verifier round. No libm.
    fn warm_frames(&self, slot: &Slot) -> u32 {
        let fs = f64::from(self.sample_rate);
        // The prototype's poles are 2 fs g (-k / 2 +- sqrt(k^2 / 4 - 1)): the slowest decays at 2 fs g (k / 2 - sqrt(max(k^2
        // / 4 - 1, 0))), so 6.9 fs over that is 60 dB (6.9 Q fs / (pi f0) for k < 2).
        let ring = |c: &[f64; 5]| {
            let (g, k) = (c[0], c[1]);
            6.9 / (g * (k - 2.0 * (0.25 * k * k - 1.0).max(0.0).sqrt()))
        };
        let floor = f64::from(filters::WARM_MS) * fs / 1000.0;
        (ring(&slot.coef).max(ring(&slot.end)).clamp(floor, WARM_MAX_S * fs) + 0.5) as u32
    }

    /// Everything lands on its target with no fade; the filter memory is kept unless the setup changed.
    fn settle(&mut self) {
        self.freq.snap(self.freq.target());
        self.gain.snap(self.gain.target());
        self.q.snap(self.q.target());
        self.law_now = self.law as u32;
        self.law_from = self.law_now;
        self.blend.snap(1.0);
        self.corner.snap(self.freq.target());
        self.g = filters::prewarp(f64::from(self.freq.target()), self.sample_rate);
        let setup = self.wanted();
        let mut slot = self.a;
        if slot.setup != setup {
            slot.clear();
        }
        self.a = self.configure(slot, setup);
        self.b = self.a;
        self.warm = 0;
        self.span = 0;
        self.fade = Crossfade::new(self.fade_frames());
    }

    fn settled(&self) -> bool {
        self.freq.is_settled() && self.gain.is_settled() && self.q.is_settled() && self.blend.is_settled()
    }

    /// Nothing for a segment start to do: no transition, no ramp, the setup wanted, the values at rest.
    fn is_idle(&self) -> bool {
        !self.transition() && self.span == 0 && self.wanted() == self.a.setup && self.law as u32 == self.law_now && self.settled()
    }

    /// Starts a crossfade on a setup change; while a value moves, a new design span every DESIGN_SEGMENTS segments: the
    /// smoothers move a whole span, and the coefficients ramp linearly to the design there. stereo: the block has a
    /// right channel.
    fn begin_segment(&mut self, stereo: bool) {
        let law = self.law as u32;
        if law != self.law_now {
            // Q_eff moves from the law in force to the new one through the design ramp.
            self.law_from = self.law_now;
            self.law_now = law;
            self.blend.snap(0.0);
            self.blend.set_target(1.0);
        }
        let wanted = self.wanted();
        if !self.transition() && wanted != self.a.setup {
            let warm = if wanted.is_biquad() && wanted.moves_only(&self.a.setup) {
                // The same filter in another placement: the old slot with each kept channel's state; warmed only when
                // a new state needed a part the old placement did not filter.
                let (svf, exact) = carry_state(self.a.setup.place, wanted.place, self.a.svf, stereo);
                self.b = self.a;
                self.b.setup = wanted;
                self.b.svf = svf;
                if exact { 0 } else { self.warm_frames(&self.b) }
            } else {
                // The new slot starts cleared and warms as long as its slowest pole needs, at least WARM_MS (a cut:
                // filters::warm_frames).
                self.b = self.configure(Slot::new(), wanted);
                if wanted.is_cut() {
                    self.corner.warm_frames(&self.b.shape)
                } else if wanted.is_biquad() {
                    self.warm_frames(&self.b)
                } else {
                    0
                }
            };
            if warm > 0 {
                self.warm = warm;
            } else {
                self.fade.start();
            }
        }
        if self.span > 0 || self.settled() {
            return;
        }
        for _ in 0..DESIGN_SEGMENTS {
            self.freq.advance_segment();
            self.gain.advance_segment();
            self.q.advance_segment();
            self.blend.advance_segment();
        }
        self.span = DESIGN_SEGMENTS;
        if self.a.setup.is_biquad()
            && let Some(coef) = self.design_slot(false)
        {
            self.a.aim(coef);
        }
        if self.transition()
            && self.b.setup.is_biquad()
            && let Some(coef) = self.design_slot(true)
        {
            self.b.aim(coef);
        }
    }

    fn end_segment(&mut self) {
        if self.span > 0 {
            self.span -= 1;
            if self.span == 0 {
                self.a.land();
                self.b.land();
            }
        }
    }

    fn run(&mut self, left: &mut [f64], mut right: Option<&mut [f64]>) {
        let transition = self.transition();
        let cut = self.a.setup.is_cut() || (transition && self.b.setup.is_cut());
        // The corner only runs for a cut; its first sample tells whether it moves this run.
        let mut first = if cut { Some(self.corner.next()) } else { None };
        if !transition {
            if !first.is_some_and(|(_, moving)| moving) {
                if self.span == 0 || !self.a.setup.is_biquad() {
                    self.a.run_settled(left, right);
                } else {
                    self.a.run_ramp(left, right);
                }
                return;
            }
        }
        for j in 0..left.len() {
            if cut {
                let (g, moving) = first.take().unwrap_or_else(|| self.corner.next());
                if moving {
                    self.g = g;
                    if self.a.setup.is_cut() {
                        self.a.cut = filters::coefs(&self.a.shape, g);
                    }
                    if self.transition() && self.b.setup.is_cut() {
                        self.b.cut = filters::coefs(&self.b.shape, g);
                    }
                }
            }
            if !self.a.setup.on && !self.transition() {
                continue;
            }
            let (xl, xr) = (left[j], right.as_deref().map(|r| r[j]));
            self.a.advance();
            let (mut l, mut r) = self.a.process(xl, xr);
            if self.warm > 0 {
                // The new cascade runs on the live input, unheard.
                self.b.advance();
                let _ = self.b.process(xl, xr);
                self.warm -= 1;
                if self.warm == 0 {
                    self.fade.start();
                }
            } else if self.fade.is_active() {
                self.b.advance();
                let (nl, nr) = self.b.process(xl, xr);
                let (from, to) = self.fade.next();
                let (from, to) = (from as f64, to as f64);
                l = from * l + to * nl;
                r = r.zip(nr).map(|(r, nr)| from * r + to * nr);
                if !self.fade.is_active() {
                    std::mem::swap(&mut self.a, &mut self.b);
                }
            }
            left[j] = l;
            if let (Some(out), Some(r)) = (right.as_deref_mut(), r) {
                out[j] = r;
            }
        }
    }

    /// Control thread (libm). The band's settle at its targets (dsp/CONTRACT.md, Settle): 0 when off; a cut rings by its
    /// shape; a biquad decays by the slowest pole of its own design, from |10^(|g|/20) - 1| for bell, shelves and tilt
    /// and from 1 for notch, band pass and all pass. A band with no design counts 0.
    fn settle_ms(&self) -> f64 {
        if self.on < 0.5 {
            return 0.0;
        }
        let kind = self.kind as u32;
        let (freq, gain, q) = (f64::from(self.freq.target()), f64::from(self.gain.target()), f64::from(self.q.target()));
        if kind == LOW_CUT || kind == HIGH_CUT {
            return settle::ring_ms(&filters::shape(self.slope, Alignment::Butterworth), freq, self.sample_rate);
        }
        let q_eff = effective_q(kind, self.law as u32, gain, q);
        let Some([_, _, _, a1, a2]) = design_band(kind, f64::from(self.sample_rate), freq, gain, q_eff) else {
            return 0.0;
        };
        let depth = match kind {
            NOTCH | BAND_PASS | ALL_PASS => 1.0,
            _ => (10f64.powf(gain.abs() / 20.0) - 1.0).abs(),
        };
        settle::pole_ms(depth, a1, a2, self.sample_rate)
    }

    /// Audio-safe. Whether from's state may be copied into this band (dsp/CONTRACT.md, Built-in modules, eq): the same
    /// rate and running structure, no slot change running or pending in either, and from at rest (smoothers, the Q-law
    /// blend and its pending start, the design span, and a running cut's corner).
    fn can_adopt(&self, from: &Band) -> bool {
        let pending = |band: &Band| band.transition() || band.wanted() != band.a.setup;
        let at_rest = from.settled()
            && from.span == 0
            && from.law as u32 == from.law_now
            && (!from.a.setup.is_cut() || from.corner.is_settled());
        self.sample_rate == from.sample_rate && !pending(self) && !pending(from) && self.a.setup == from.a.setup && at_rest
    }

    /// Audio-safe. The running slot's filter states per channel from from (can_adopt first); coefficients, ramps, the
    /// design cache, the corner and every smoother stay this band's.
    fn adopt(&mut self, from: &Band) {
        if self.a.setup.on {
            self.a.svf = from.a.svf;
            self.a.cascade = from.a.cascade;
        }
    }

    fn clear_if_bad(&mut self) {
        if !self.a.state_is_finite() || !self.b.state_is_finite() {
            self.a.clear();
            self.b.clear();
        }
    }

    /// Control thread (libm). The band's magnitude in dB at the target params and each frequency, whether or not it is on
    /// (the caller checks that); None when it has no stable design (types 4 and 5 always have one).
    fn response_db(&self, sample_rate: u32, freq_hz: &[f64]) -> Option<Vec<f64>> {
        let kind = self.kind as u32;
        let (freq, gain, q) = (f64::from(self.freq.target()), f64::from(self.gain.target()), f64::from(self.q.target()));
        if kind == LOW_CUT || kind == HIGH_CUT {
            let shape = filters::shape(self.slope, Alignment::Butterworth);
            let g = filters::prewarp(freq, sample_rate);
            return Some(freq_hz.iter().map(|&f| filters::magnitude_db(&shape, g, f, sample_rate, kind == LOW_CUT)).collect());
        }
        let fs = f64::from(sample_rate);
        let [b0, b1, b2, a1, a2] = design_band(kind, fs, freq, gain, effective_q(kind, self.law as u32, gain, q))?;
        Some(
            freq_hz
                .iter()
                .map(|&f| {
                    let w = 2.0 * PI * f / fs;
                    let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
                    let (nr, ni) = (b0 + b1 * c1 + b2 * c2, b1 * s1 + b2 * s2);
                    let (dr, di) = (1.0 + a1 * c1 + a2 * c2, a1 * s1 + a2 * s2);
                    10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di)).log10()
                })
                .collect(),
        )
    }

    fn apply(&mut self, field: Field, value: f32, info: &ParamInfo) {
        match field {
            Field::On => self.on = nearest_step(&ON_STEPS, value),
            Field::Kind => self.kind = nearest_step(&TYPE_STEPS, value),
            Field::Freq => {
                let hz = value.clamp(info.min, info.max);
                self.freq.set_target(hz);
                self.corner.set_hz(hz);
            }
            Field::Gain => self.gain.set_target(value.clamp(info.min, info.max)),
            Field::Q => self.q.set_target(value.clamp(info.min, info.max)),
            Field::Slope => self.slope = nearest_step(&SLOPE_STEPS, value),
            Field::Law => self.law = nearest_step(&LAW_STEPS, value),
            Field::Place => self.place = nearest_step(&PLACE_STEPS, value),
        }
    }

    fn param(&self, field: Field) -> f32 {
        match field {
            Field::On => self.on,
            Field::Kind => self.kind,
            Field::Freq => self.freq.target(),
            Field::Gain => self.gain.target(),
            Field::Q => self.q.target(),
            Field::Slope => self.slope,
            Field::Law => self.law,
            Field::Place => self.place,
        }
    }
}

pub struct Eq {
    bands: [Band; BANDS],
    output: Smoother,
    /// Samples left in the running segment.
    left: usize,
    gain: f64,
    gain_step: f64,
    gain_end: f64,
}

impl Eq {
    pub fn new() -> Self {
        let mut eq = Self {
            bands: [Band::new(0), Band::new(1), Band::new(2), Band::new(3), Band::new(4), Band::new(5)],
            output: Smoother::new(SmoothKind::Linear, PARAMS[OUTPUT].default),
            left: 0,
            gain: 1.0,
            gain_step: 0.0,
            gain_end: 1.0,
        };
        ln_tables();
        for band in &mut eq.bands {
            band.prepare(48_000);
        }
        eq.settle_all();
        eq
    }

    /// How many band designs found no stable biquad (the band kept its previous coefficients). Stays 0 in every test.
    pub fn design_failures(&self) -> u64 {
        self.bands.iter().map(|b| b.failures).sum()
    }

    /// How many shelf designs found no stable matched design and used the bilinear cookbook shelf instead (not a
    /// failure).
    pub fn fallback_designs(&self) -> u64 {
        self.bands.iter().map(|b| b.fallbacks).sum()
    }

    fn settle_all(&mut self) {
        for band in &mut self.bands {
            band.settle();
        }
        self.output.snap(self.output.target());
        self.gain = db_to_gain(self.output.current());
        self.gain_end = self.gain;
        self.gain_step = 0.0;
        self.left = 0;
    }

    fn begin_segment(&mut self, stereo: bool) {
        for band in &mut self.bands {
            band.begin_segment(stereo);
        }
        if !self.output.is_settled() {
            self.gain_end = db_to_gain(self.output.advance_segment());
            self.gain_step = (self.gain_end - self.gain) / GAIN_SEGMENT as f64;
        }
        self.left = GAIN_SEGMENT;
    }

    fn end_segment(&mut self) {
        for band in &mut self.bands {
            band.end_segment();
        }
        self.gain = self.gain_end;
        self.gain_step = 0.0;
    }

    /// No band nor the output gain has anything to do at a segment start.
    fn is_idle(&self) -> bool {
        self.output.is_settled() && self.gain_step == 0.0 && self.bands.iter().all(Band::is_idle)
    }

    fn apply(&mut self, index: usize, value: f32) {
        if index == OUTPUT {
            self.output.set_target(value.clamp(PARAMS[OUTPUT].min, PARAMS[OUTPUT].max));
            return;
        }
        if let Some((band, field)) = locate(index) {
            self.bands[band].apply(field, value, &PARAMS[index]);
        }
    }
}

impl Default for Eq {
    fn default() -> Self {
        Self::new()
    }
}

fn db_to_gain(db: f32) -> f64 {
    10f64.powf(db as f64 / 20.0)
}

impl Module for Eq {
    fn prepare(&mut self, config: &ProcessConfig) -> Result<(), DspError> {
        config.check(NAME)?;
        for band in &mut self.bands {
            band.prepare(config.sample_rate);
        }
        self.output.prepare(config.sample_rate, RAMP_MS);
        self.reset();
        Ok(())
    }

    fn latency_samples(&self) -> u32 {
        0
    }

    /// The sum over the bands that are on of each band's settle at its targets (dsp/CONTRACT.md, Settle).
    fn settle_samples(&self) -> u32 {
        settle::frames(self.bands.iter().map(Band::settle_ms).sum(), self.bands[0].sample_rate)
    }

    fn reset(&mut self) {
        self.settle_all();
        for band in &mut self.bands {
            band.a.clear();
            band.b.clear();
        }
    }

    fn params(&self) -> &'static [ParamInfo] {
        &PARAMS
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index < PARAM_COUNT && value.is_finite() {
            self.apply(index, value);
        }
    }

    fn param(&self, index: usize) -> f32 {
        if index == OUTPUT {
            return self.output.target();
        }
        match locate(index) {
            Some((band, field)) => self.bands[band].param(field),
            None => 0.0,
        }
    }

    fn process(&mut self, io: &mut BlockIo<'_>) {
        let frames = io.left.len();
        let stereo = io.right.is_some();
        let mut right = io.right.as_deref_mut();
        let mut i = 0;
        while i < frames {
            if self.left == 0 {
                self.begin_segment(stereo);
            }
            // Idle segments do nothing at their starts, so an idle EQ runs up to SPAN frames at once.
            let n = if self.is_idle() { SPAN.min(frames - i) } else { self.left.min(frames - i) };
            let mut left_buf = [0.0f64; SPAN];
            let mut right_buf = [0.0f64; SPAN];
            for j in 0..n {
                left_buf[j] = io.left[i + j] as f64;
            }
            let has_right = right.as_deref().is_some_and(|r| r.len() >= i + n);
            if has_right && let Some(r) = right.as_deref() {
                for j in 0..n {
                    right_buf[j] = r[i + j] as f64;
                }
            }
            for band in &mut self.bands {
                band.run(&mut left_buf[..n], if has_right { Some(&mut right_buf[..n]) } else { None });
            }
            for j in 0..n {
                self.gain += self.gain_step;
                io.left[i + j] = (left_buf[j] * self.gain) as f32;
                if has_right && let Some(r) = right.as_deref_mut() {
                    r[i + j] = (right_buf[j] * self.gain) as f32;
                }
            }
            self.left = if n <= self.left { self.left - n } else { (GAIN_SEGMENT - (n - self.left) % GAIN_SEGMENT) % GAIN_SEGMENT };
            i += n;
            if self.left == 0 {
                self.end_segment();
            }
        }
        for band in &mut self.bands {
            band.clear_if_bad();
        }
    }

    fn load_state(&mut self, state: &ParamMap) -> Result<(), DspError> {
        let values = parse_state(NAME, &PARAMS, state)?;
        for (index, value) in values.iter().enumerate() {
            if let Some(value) = value {
                self.apply(index, *value);
            }
        }
        self.settle_all();
        Ok(())
    }

    fn flavors(&self) -> &'static [&'static str] {
        &["clean"]
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// All or nothing: every band's structure equal and ready (Band::can_adopt), then each band's running filter
    /// states are copied. No allocation, no libm.
    fn adopt_state(&mut self, from: &dyn Module) -> bool {
        let Some(from) = from.as_any().and_then(|any| any.downcast_ref::<Eq>()) else {
            return false;
        };
        if !self.bands.iter().zip(&from.bands).all(|(mine, theirs)| mine.can_adopt(theirs)) {
            return false;
        }
        for (mine, theirs) in self.bands.iter_mut().zip(&from.bands) {
            mine.adopt(theirs);
        }
        true
    }

    fn param_steps(&self, index: usize) -> &'static [f32] {
        match locate(index) {
            Some((_, Field::On)) => &ON_STEPS,
            Some((_, Field::Kind)) => &TYPE_STEPS,
            Some((_, Field::Slope)) => &SLOPE_STEPS,
            Some((_, Field::Law)) => &LAW_STEPS,
            Some((_, Field::Place)) => &PLACE_STEPS,
            _ => &[],
        }
    }

    fn param_meta(&self, index: usize) -> ParamMeta {
        let Some((band, field)) = locate(index) else {
            return ParamMeta::new("Output", Unit::Db, Scale::Linear, 1);
        };
        let kind = PARAMS[param_index(band, Field::Kind)].name;
        let when = |values: &'static [f32]| Some(Depends { param: kind, values });
        let meta = match field {
            Field::On => ParamMeta { labels: &ON_LABELS, ..ParamMeta::new("On", Unit::None, Scale::Linear, 0) },
            Field::Kind => ParamMeta { labels: &TYPE_LABELS, ..ParamMeta::new("Type", Unit::None, Scale::Linear, 0) },
            Field::Freq => ParamMeta::new("Freq", Unit::Hz, Scale::Log, 0),
            Field::Gain => ParamMeta { depends: when(&GAIN_TYPES), ..ParamMeta::new("Gain", Unit::Db, Scale::Linear, 1) },
            Field::Q => ParamMeta { depends: when(&Q_TYPES), ..ParamMeta::new("Q", Unit::Q, Scale::Log, 2) },
            Field::Slope => ParamMeta {
                labels: &SLOPE_LABELS,
                depends: when(&SLOPE_TYPES),
                ..ParamMeta::new("Slope", Unit::DbPerOct, Scale::Linear, 0)
            },
            Field::Law => ParamMeta {
                labels: &LAW_LABELS,
                depends: when(&LAW_TYPES),
                ..ParamMeta::new("Q law", Unit::None, Scale::Linear, 0)
            },
            Field::Place => ParamMeta { labels: &PLACE_LABELS, ..ParamMeta::new("Place", Unit::None, Scale::Linear, 0) },
        };
        ParamMeta { group: BAND_GROUPS[band], ..meta }
    }

    fn label(&self) -> &'static str {
        "EQ"
    }

    fn category(&self) -> &'static str {
        "eq"
    }

    /// "Total" (the bands that are on in the stereo placement, plus output_db), "Band n" per band that is on, then a
    /// total per other placement some band uses ("Total Left", "Total Right", "Total Mid", "Total Side": that placement's
    /// bands plus the stereo bands plus output_db). A band with no stable design is left out of every curve. On one
    /// channel left and mid bands count as stereo and right and side bands do nothing, so no placement total exists.
    fn curves(&self, sample_rate: u32, channels: usize, points: usize) -> Vec<Curve> {
        let (freq_hz, _) = curve_axes(sample_rate, points);
        let output = f64::from(self.output.target());
        let bands: Vec<(usize, Option<u32>, Vec<f64>)> = self
            .bands
            .iter()
            .enumerate()
            .filter(|(_, band)| band.on >= 0.5)
            .filter_map(|(n, band)| {
                let place = match (channels, band.place as u32) {
                    (1, LEFT | MID) => Some(STEREO),
                    (1, RIGHT | SIDE) => None,
                    (_, place) => Some(place),
                };
                band.response_db(sample_rate, &freq_hz).map(|db| (n + 1, place, db))
            })
            .collect();
        let total = |label: &str, uses: &dyn Fn(u32) -> bool| {
            let mut sum = vec![output; freq_hz.len()];
            for (_, _, db) in bands.iter().filter(|(_, place, _)| place.is_some_and(uses)) {
                sum.iter_mut().zip(db).for_each(|(s, d)| *s += d);
            }
            Curve::Response { label: label.to_string(), db: sum.into_iter().map(floor_db).collect() }
        };
        let mut curves = vec![total("Total", &|place| place == STEREO)];
        for (n, _, db) in &bands {
            curves.push(Curve::Response { label: format!("Band {n}"), db: db.iter().copied().map(floor_db).collect() });
        }
        for (place, label) in [(LEFT, "Total Left"), (RIGHT, "Total Right"), (MID, "Total Mid"), (SIDE, "Total Side")] {
            if bands.iter().any(|(_, p, _)| *p == Some(place)) {
                curves.push(total(label, &|p| p == STEREO || p == place));
            }
        }
        curves
    }
}
