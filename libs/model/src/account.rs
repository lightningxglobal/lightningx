use serde::{Deserialize, Serialize};

/// Trading account number within one user; account 0 is the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct TradingAccountNo(pub u16);

impl TradingAccountNo {
    pub const DEFAULT: Self = Self(0);
}
