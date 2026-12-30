//! Counted UTF-16 for GDI. No heap storage or trailing NUL is required.
use std::fmt::{self, Write};

pub struct Label {
    units: [u16; 256],
    len: usize,
}

impl Label {
    pub fn new(value: impl fmt::Display) -> Option<Self> {
        let mut label = Self {
            units: [0; 256],
            len: 0,
        };
        write!(label, "{value}").ok()?;
        Some(label)
    }

    pub fn units(&mut self) -> &mut [u16] {
        &mut self.units[..self.len]
    }
}

impl Write for Label {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let mut end = self.len;
        for unit in s.encode_utf16() {
            if unit == 0 {
                return Err(fmt::Error);
            }
            *self.units.get_mut(end).ok_or(fmt::Error)? = unit;
            end += 1;
        }
        self.len = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ByteSize, Language::*};

    #[test]
    fn bounded_names_are_not_split_or_nul_terminated() {
        for n in [253, 254] {
            let name = format!("{}📁", "я".repeat(n));
            let mut label = Label::new(&name).unwrap();
            assert_eq!(label.units().len(), n + 2);
            assert_eq!(String::from_utf16(label.units()).unwrap(), name);
        }
        assert!(Label::new(format_args!("{}📁", "я".repeat(255))).is_none());
        assert!(Label::new("one\0two").is_none());
        let mut prefix = Label::new("я".repeat(255)).unwrap();
        assert!(prefix.write_str("📁").is_err());
        assert_eq!(prefix.units().len(), 255);
    }

    #[test]
    fn measured_labels_round_once_in_both_languages() {
        for (n, ru, en) in [
            (0, "0 Б", "0 B"),
            (1280, "1,3 КиБ", "1.3 KiB"),
            ((1 << 20) - 1, "1 МиБ", "1 MiB"),
            (
                u128::MAX,
                "302231454903657293676544 ПиБ",
                "302231454903657293676544 PiB",
            ),
        ] {
            for (lang, expected) in [(Ru, ru), (En, en)] {
                let mut label = Label::new(format_args!("Тест {}", ByteSize(n, lang))).unwrap();
                assert_eq!(
                    String::from_utf16(label.units()).unwrap(),
                    format!("Тест {expected}")
                );
            }
        }
    }
}
