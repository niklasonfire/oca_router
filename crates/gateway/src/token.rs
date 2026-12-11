use std::{
    fmt::Write as _,
    fs,
    io::{self, Write},
    path::Path,
};

use axum::http::{HeaderMap, header};
use subtle::ConstantTimeEq;

use crate::{CONTROL_API_TOKEN_BYTES, CONTROL_API_TOKEN_FILE, read_daemon_control_api_token};

pub fn load_or_create_control_api_token(directory: &Path) -> io::Result<String> {
    match read_daemon_control_api_token(directory) {
        Ok(token) => return Ok(token),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }

    fs::create_dir_all(directory)?;
    let mut random = [0; CONTROL_API_TOKEN_BYTES];
    getrandom::fill(&mut random).map_err(io::Error::other)?;
    let mut token = String::with_capacity(2 * random.len());
    for byte in random {
        write!(&mut token, "{byte:02x}").unwrap();
    }

    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.write_all(token.as_bytes())?;
    file.as_file().sync_all()?;
    // Publish only a complete token, and keep the first one if daemons start concurrently.
    match file.persist_noclobber(directory.join(CONTROL_API_TOKEN_FILE)) {
        Ok(_) => {
            #[cfg(unix)]
            fs::File::open(directory)?.sync_all()?;
            Ok(token)
        }
        Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
            read_daemon_control_api_token(directory)
        }
        Err(error) => Err(error.error),
    }
}

pub fn bearer_token_matches(headers: &HeaderMap, expected: &[u8]) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let token = values
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, token)| token.trim_start_matches(' ').as_bytes());
    // Token length is public. Compare all bytes of credentials of that length.
    values.next().is_none() && token.is_some_and(|token| bool::from(expected.ct_eq(token)))
}
