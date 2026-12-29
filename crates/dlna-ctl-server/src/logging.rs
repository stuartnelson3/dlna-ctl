//! The log. `RUST_LOG` changes the level. Only the debug level has titles and
//! addresses.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

use env_logger::{Builder, Target};
use log::LevelFilter;

/// For a service. Its manager keeps what comes here, and adds the time.
pub fn to_stderr() {
    builder()
        .format(|output, record| {
            let text = clean(&record.args().to_string());
            writeln!(output, "{} {text}", record.level())
        })
        .init();
}

fn builder() -> Builder {
    let mut builder = Builder::new();
    builder.filter_level(LevelFilter::Info).parse_default_env();
    builder
}

/// Adds to the file. A full screen has no room for a log.
pub fn to_file(path: &Path) -> io::Result<()> {
    let file = open(path)?;
    let start = Instant::now();
    builder()
        .target(Target::Pipe(Box::new(file)))
        .format(move |output, record| {
            let time = start.elapsed().as_secs_f32();
            let text = clean(&record.args().to_string());
            writeln!(output, "{time:9.3} {} {text}", record.level())
        })
        .init();
    Ok(())
}

fn open(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    // The log can show what someone listens to.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options.open(path)?;
    // The mode above counts only for a new file.
    #[cfg(unix)]
    if file.metadata()?.is_file() {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o600);
        file.set_permissions(mode)?;
    }
    Ok(file)
}

/// One line for each record, and nothing that a terminal would act on.
fn clean(text: &str) -> String {
    text.replace(char::is_control, " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_one_line_without_control_characters() {
        assert_eq!(clean("a\nb\u{1b}[2Jc\u{9b}d"), "a b [2Jc d");
        assert_eq!(clean("Sigur Rós"), "Sigur Rós");
    }

    #[cfg(unix)]
    #[test]
    fn an_old_log_becomes_private() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("log");
        std::fs::write(&path, "old\n").unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o644)).unwrap();
        open(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old\n");
        // This is not a file, and its permissions are not ours to change.
        assert!(open(Path::new("/dev/null")).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_read_the_log() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("log");
        to_file(&path).unwrap();
        log::info!("one\ntwo");
        log::debug!("a title");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("INFO one two\n"), "{content}");
        assert!(!content.contains("a title"));
    }
}
