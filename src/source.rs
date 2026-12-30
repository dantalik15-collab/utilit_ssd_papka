//! Strict classification of a QueryDosDeviceW result before any path access.
use std::fmt;

const PREFIX: &str = r"\Device\HarddiskVolume";

/// A device name, not proof of filesystem identity or local storage.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Volume(u32);

impl Volume {
    /// Reject previous mappings too. Only inspect the returned character count,
    /// never a zero left over from initialization of the caller's buffer.
    pub fn parse(raw: &[u16]) -> Option<Self> {
        let single = raw.strip_suffix(&[0])?;
        let path = single.strip_suffix(&[0]).unwrap_or(single);
        let (prefix, digits) = path.split_at_checked(PREFIX.len())?;
        if !prefix.iter().copied().eq(PREFIX.encode_utf16())
            || !(1..=10).contains(&digits.len())
            || digits[0] == u16::from(b'0')
        {
            return None;
        }
        let mut id = 0u32;
        for &c in digits {
            let digit = c.checked_sub(u16::from(b'0'))?;
            if digit > 9 {
                return None;
            }
            id = id.checked_mul(10)?.checked_add(u32::from(digit))?;
        }
        Some(Self(id))
    }
}

impl fmt::Display for Volume {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{PREFIX}{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(text: &str) -> Option<Volume> {
        Volume::parse(&text.encode_utf16().collect::<Vec<_>>())
    }
    #[test]
    fn exact_single_local_target_round_trips() {
        for id in [1, 21, u32::MAX] {
            let name = format!(r"\Device\HarddiskVolume{id}");
            for end in ["\0", "\0\0"] {
                assert_eq!(parse(&format!("{name}{end}")).unwrap().to_string(), name);
            }
        }
    }
    #[test]
    fn rejects_redirects_before_querying_the_drive() {
        for path in [
            r"\\server\share",
            r"\Device\Mup\host\share",
            r"\Device\LanmanRedirector\host",
            r"\Device\WebDavRedirector\host",
            r"\??\C:\folder",
            r"\??\UNC\host\share",
            r"\\?\GLOBALROOT\Device\HarddiskVolume3",
            r"\Device\HarddiskVolume2\subdir",
            r"\Device\HarddiskVolumeShadowCopy2",
            r"\Device\CdRom0",
        ] {
            assert_eq!(parse(&format!("{path}\0\0")), None);
        }
    }
    #[test]
    fn rejects_ambiguous_malformed_or_truncated_answers() {
        for tail in [
            "",
            "1",
            "\0",
            "0\0",
            "01\0",
            "+1\0",
            "１\0",
            "4294967296\0",
            "4\0\0\0",
            "1\0x",
            "1\0\\Device\\HarddiskVolume2\0\0",
            "1\0\\Device\\Mup\0\0",
        ] {
            assert_eq!(parse(&format!("{PREFIX}{tail}")), None);
        }
        let mut raw: Vec<_> = PREFIX.encode_utf16().collect();
        raw.extend([0xd800, 0]);
        assert_eq!(Volume::parse(&raw), None);
        assert_eq!(Volume::parse(&[]), None);
    }
}
