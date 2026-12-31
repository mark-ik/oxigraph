//! Keep large literal copies interruptible through conversion to OxString.

pub(crate) const BLOCK: usize = 64 * 1024;

pub(crate) fn buffer(bytes: usize) -> String {
    // oxstr stores its reference count and capacity after the string. Leave
    // space for both so the final conversion need not move the whole buffer.
    String::with_capacity(bytes + size_of::<[usize; 2]>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_literal_reuses_the_checked_copy() {
        let mut bytes = buffer(BLOCK);
        bytes.push_str(&"a".repeat(BLOCK));
        let before = bytes.as_ptr();
        let value = oxrdf::Literal::from(bytes);
        assert_eq!(before, value.value().as_ptr());
    }
}
