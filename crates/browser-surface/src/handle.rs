use std::{fmt, path::PathBuf, str::FromStr};

const HELPER: usize = 16;
const SECRET: usize = 48;

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Handle(String);

#[derive(Debug, PartialEq, Eq)]
pub struct InvalidHandle;

impl fmt::Display for InvalidHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid browser surface handle")
    }
}

impl std::error::Error for InvalidHandle {}

impl fmt::Debug for Handle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Handle({}…)", self.helper())
    }
}

impl FromStr for Handle {
    type Err = InvalidHandle;

    fn from_str(text: &str) -> Result<Self, InvalidHandle> {
        let hexadecimal = text.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        if text.len() == HELPER + SECRET && hexadecimal { Ok(Self(text.to_owned())) } else { Err(InvalidHandle) }
    }
}

impl Handle {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn helper(&self) -> &str {
        &self.0[..HELPER]
    }

    pub fn socket(&self) -> Option<PathBuf> {
        socket_of(self.helper())
    }
}

pub fn directory() -> Option<PathBuf> {
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    runtime.is_absolute().then(|| runtime.join("herdr-cef"))
}

pub fn socket_of(helper: &str) -> Option<PathBuf> {
    Some(directory()?.join(format!("{helper}.sock")))
}

#[cfg(target_os = "linux")]
fn random_hex(length: usize) -> std::io::Result<String> {
    use std::io::Read;
    let mut bytes = vec![0; length / 2];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(target_os = "linux")]
pub fn new_helper() -> std::io::Result<String> {
    random_hex(HELPER)
}

#[cfg(target_os = "linux")]
pub fn issue(helper: &str) -> std::io::Result<Handle> {
    format!("{helper}{}", random_hex(SECRET)?).parse().map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_exact_lowercase_hexadecimal_is_a_handle() {
        let good = "0123456789abcdef".repeat(4);
        assert_eq!(good.parse::<Handle>().unwrap().helper(), "0123456789abcdef");
        for bad in ["", "../../../etc/passwd", &good[1..], &format!("{good}0"), &good.to_uppercase(), &format!("/{}", &good[1..])] {
            assert_eq!(bad.parse::<Handle>(), Err(InvalidHandle), "{bad}");
        }
    }

    #[test]
    fn debug_output_hides_the_secret() {
        let handle: Handle = "0123456789abcdef".repeat(4).parse().unwrap();
        assert_eq!(format!("{handle:?}"), "Handle(0123456789abcdef…)");
    }
}
