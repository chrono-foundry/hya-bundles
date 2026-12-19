//! Typed business messages shared by Loop and independent evaluators.
//!
//! Hash the entire corresponding JSON schema file, including the final LF.
//! The bus enforces its message budget. Revision 1 uses little-endian u16
//! lengths for each UTF-8 field and list count. Consume every message fully.

mod codec;
mod messages;
#[cfg(test)]
mod tests;

pub use codec::Error;
pub use messages::{Directive, Input, Plan, Stop, Verdict, VerdictRef};

/// Namespace for the three independent Loop routes.
pub const NAMESPACE: &str = "loop/evaluation";
/// Major contract version.
pub const MAJOR: u32 = 1;
/// Exact revision for the contracts below.
pub const REVISION: u32 = 1;

/// Stable operation identity within the Loop namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contract {
    /// Name used in directory discovery and invocation.
    pub operation: &'static str,
    /// Digest of the contract for both directions.
    pub schema_sha256: [u8; 32],
}

/// Accepts [`Input`] and returns [`Verdict`].
pub const VERIFIER: Contract = Contract {
    operation: "verifier",
    schema_sha256: [
        101, 226, 160, 220, 221, 16, 68, 190, 31, 174, 162, 245, 134, 2, 8, 250, 214, 172, 60, 134,
        222, 250, 63, 150, 121, 181, 246, 87, 129, 233, 213, 176,
    ],
};

/// Accepts [`Plan`] and returns [`Directive`].
pub const PLANNER: Contract = Contract {
    operation: "planner",
    schema_sha256: [
        91, 41, 39, 223, 114, 74, 85, 78, 212, 153, 166, 10, 132, 54, 229, 157, 30, 15, 15, 30,
        230, 112, 133, 187, 175, 94, 76, 13, 216, 157, 227, 118,
    ],
};

/// Accepts [`Input`] and returns [`Stop`].
pub const SHOULD_STOP: Contract = Contract {
    operation: "should_stop",
    schema_sha256: [
        168, 53, 147, 77, 133, 17, 98, 153, 143, 198, 217, 122, 91, 210, 145, 186, 62, 71, 114,
        224, 83, 241, 152, 47, 229, 38, 100, 200, 202, 185, 86, 83,
    ],
};
