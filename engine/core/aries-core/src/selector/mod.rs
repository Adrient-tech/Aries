#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use aries_selector::{QueryEngine, SelectorError, SelectorErrorKind};

pub mod error {
    #[allow(unused_imports)]
    pub use aries_selector::{SelectorError, SelectorErrorKind};
}
