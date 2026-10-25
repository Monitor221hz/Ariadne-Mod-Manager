pub mod modl;
pub mod nxm;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC};

pub(crate) const ESCAPE_DATA_STRING: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub trait SchemeLink {
    fn scheme(&self) -> &'static str;
}
