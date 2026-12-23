//! The command line on Windows, where `"C:\My Music\"` is a trap: tab completion in cmd and in
//! Windows PowerShell ends a folder with `\`, the shell puts quotes around it, and by C's rules
//! `\"` is a quote inside the argument. The folder then swallows the rest of the line.

/// [`std::env::args_os`], with a quoted folder that ends in `\` read as the person meant it.
pub(super) fn args() -> Vec<std::ffi::OsString> {
    #[cfg(windows)]
    if let Some(fixed) = given().as_deref().and_then(resplit) {
        return fixed.into_iter().map(Into::into).collect();
    }
    std::env::args_os().collect()
}

#[cfg(windows)]
fn given() -> Option<String> {
    // SAFETY: the pointer is to this process's own NUL-terminated command line, which lives as
    // long as the process does.
    unsafe {
        let line = windows_sys::Win32::System::Environment::GetCommandLineW();
        let len = (0..).take_while(|&i| *line.add(i) != 0).count();
        String::from_utf16(std::slice::from_raw_parts(line, len)).ok()
    }
}

/// `None` when nothing on the line needs the correction, so the ordinary rules stand.
#[cfg(any(windows, test))]
fn resplit(line: &str) -> Option<Vec<String>> {
    let c: Vec<char> = line.chars().collect();
    // The program's own name has no escapes: it ends at its closing quote, or at a space.
    let mut i = 0;
    let program: String = if c.first() == Some(&'"') {
        i = 1 + c[1..].iter().position(|x| *x == '"')?;
        i += 1;
        c[1..i - 1].iter().collect()
    } else {
        i += c.iter().position(|x| x.is_whitespace())?;
        c[..i].iter().collect()
    };
    let mut args = vec![program];
    let mut corrected = false;
    loop {
        while c.get(i).is_some_and(|x| x.is_whitespace()) {
            i += 1;
        }
        if i >= c.len() {
            break;
        }
        if let Some((folder, end)) = quoted_folder(&c, i) {
            args.push(folder);
            corrected = true;
            i = end;
        } else {
            args.push(ordinary(&c, &mut i));
        }
    }
    corrected.then_some(args)
}

/// A quoted argument starting at `i` whose first `\"` is followed by a space or the end of the
/// line, and which either looks like a path or would otherwise never be closed. Returns it
/// without the last `\` (kept for a drive, `C:\`), and where it ends.
#[cfg(any(windows, test))]
fn quoted_folder(c: &[char], i: usize) -> Option<(String, usize)> {
    if c[i] != '"' {
        return None;
    }
    let close = i + 1 + c[i + 1..].iter().position(|x| *x == '"')?;
    let inside: String = c[i + 1..close].iter().collect();
    let slashes = inside.len() - inside.trim_end_matches('\\').len();
    let ends = c.get(close + 1).is_none_or(|x| x.is_whitespace());
    if slashes.is_multiple_of(2) || !ends {
        return None;
    }
    let b = inside.as_bytes();
    let path = (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\')
        || [r"\\", r".\", r"..\"].iter().any(|p| inside.starts_with(p));
    let never_closed = || !c[close + 1..].contains(&'"');
    if !path && !never_closed() {
        return None;
    }
    let folder = inside.trim_end_matches('\\');
    let folder = if folder.ends_with(':') || folder.is_empty() {
        inside.as_str()
    } else {
        folder
    };
    Some((folder.to_owned(), close + 1))
}

/// One argument by the C runtime's rules, as `std::env::args_os` reads it.
#[cfg(any(windows, test))]
fn ordinary(c: &[char], i: &mut usize) -> String {
    let mut out = String::new();
    let mut quoted = false;
    while let Some(&x) = c.get(*i) {
        match x {
            '\\' => {
                let n = c[*i..].iter().take_while(|x| **x == '\\').count();
                *i += n;
                if c.get(*i) == Some(&'"') {
                    out.extend(std::iter::repeat_n('\\', n / 2));
                    if n % 2 == 1 {
                        out.push('"');
                        *i += 1;
                    }
                } else {
                    out.extend(std::iter::repeat_n('\\', n));
                }
            }
            '"' if quoted && c.get(*i + 1) == Some(&'"') => {
                out.push('"');
                *i += 2;
            }
            '"' => {
                quoted = !quoted;
                *i += 1;
            }
            x if x.is_whitespace() && !quoted => break,
            x => {
                out.push(x);
                *i += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(line: &str) -> Option<Vec<String>> {
        resplit(&format!(r#""C:\Program Files\stemma.exe" {line}"#)).map(|a| a[1..].to_vec())
    }

    #[test]
    fn a_folder_ending_in_a_backslash_does_not_swallow_the_rest() {
        assert_eq!(
            split(r#"link p --dir "C:\My Music\" --create"#).unwrap(),
            ["link", "p", "--dir", r"C:\My Music", "--create"]
        );
        // Two of them, a share, a relative one, and the last thing on the line.
        assert_eq!(
            split(r#"restore-store --from "D:\my backup\" --to "E:\new store\""#).unwrap(),
            [
                "restore-store",
                "--from",
                r"D:\my backup",
                "--to",
                r"E:\new store"
            ]
        );
        assert_eq!(
            split(r#"sync "\\nas\my music\""#).unwrap()[1],
            r"\\nas\my music"
        );
        assert_eq!(split(r#"sync ".\My Music\""#).unwrap()[1], r".\My Music");
        // cmd completes a name with nothing before it.
        assert_eq!(
            split(r#"link p --dir "My Music\" --create"#).unwrap(),
            ["link", "p", "--dir", "My Music", "--create"]
        );
        assert_eq!(split(r#"sync "C:\""#).unwrap()[1], r"C:\");
    }

    #[test]
    fn everything_else_is_left_to_the_ordinary_rules() {
        for line in [
            "sync",
            r"sync C:\Music\",
            r#"sync "C:\My Music""#,
            r#"sync "C:\My Music\\""#,
            r#"snapshot p --dir x -m "12\" mix""#,
            r#"snapshot p --dir x -m "say \"hi\" now""#,
        ] {
            assert_eq!(split(line), None, "{line}");
        }
        // Beside a corrected one, the others still follow them.
        assert_eq!(
            split(r#"snapshot p --dir "C:\My Music\" -m "the \"best\" take" "" a"b c"d"#).unwrap()
                [3..],
            [r"C:\My Music", "-m", r#"the "best" take"#, "", "ab cd"]
        );
    }
}
