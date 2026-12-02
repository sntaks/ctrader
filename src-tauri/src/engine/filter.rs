//! Which master trades the follower copies, by symbol and contract family (Laravel's `allowsTrade`).
//! An empty list allows everything.

use serde::{Deserialize, Serialize};
use specta::Type;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub enum TradeTypeGroup {
    /// Digit Matches
    DM,
    /// Digit Differs
    DD,
    /// Digit Odd/Even
    OE,
    /// Digit Under/Over
    UO,
    /// Touch/No Touch
    TNT,
    /// Rise/Fall
    RF,
}

impl TradeTypeGroup {
    pub fn contract_types(self) -> &'static [&'static str] {
        match self {
            Self::DM => &["DIGITMATCH"],
            Self::DD => &["DIGITDIFF"],
            Self::OE => &["DIGITODD", "DIGITEVEN"],
            Self::UO => &["DIGITUNDER", "DIGITOVER"],
            Self::TNT => &["ONETOUCH", "NOTOUCH"],
            Self::RF => &["CALL", "PUT"],
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct TradeFilter {
    /// Deriv `underlying_symbol`s, e.g. `R_10`, `1HZ100V`, `frxEURUSD`.
    pub symbols: Vec<String>,
    pub trade_types: Vec<TradeTypeGroup>,
}

impl TradeFilter {
    pub fn allows(&self, symbol: &str, contract_type: &str) -> bool {
        let symbol_ok = self.symbols.is_empty() || self.symbols.iter().any(|s| s == symbol);
        let type_ok = self.trade_types.is_empty()
            || self
                .trade_types
                .iter()
                .any(|group| group.contract_types().contains(&contract_type));

        symbol_ok && type_ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(symbols: &[&str], types: &[TradeTypeGroup]) -> TradeFilter {
        TradeFilter {
            symbols: symbols.iter().map(|s| s.to_string()).collect(),
            trade_types: types.to_vec(),
        }
    }

    #[test]
    fn empty_filter_allows_everything() {
        assert!(TradeFilter::default().allows("R_50", "CALLE"));
    }

    #[test]
    fn symbols_and_types_must_both_match() {
        let f = filter(&["R_10", "frxGBPUSD"], &[TradeTypeGroup::DM]);
        assert!(f.allows("R_10", "DIGITMATCH"));
        assert!(f.allows("frxGBPUSD", "DIGITMATCH"));
        assert!(!f.allows("R_50", "DIGITMATCH"));
        assert!(!f.allows("R_10", "DIGITDIFF"));
    }

    #[test]
    fn a_group_covers_both_sides_of_a_pair() {
        let f = filter(&[], &[TradeTypeGroup::OE]);
        assert!(f.allows("R_50", "DIGITODD"));
        assert!(f.allows("R_50", "DIGITEVEN"));
        assert!(!f.allows("R_50", "CALL"));
    }

    #[test]
    fn type_filter_works_without_a_symbol_filter() {
        let f = filter(&[], &[TradeTypeGroup::DM]);
        assert!(f.allows("1HZ100V", "DIGITMATCH"));
    }
}
