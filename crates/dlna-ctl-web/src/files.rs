//! The files of the page. They are a part of the program, so no request
//! reaches the file system.

#[derive(Debug, PartialEq, Eq)]
pub struct File {
    pub path: &'static str,
    pub kind: &'static str,
    pub content: &'static [u8],
}

const SCRIPT: &str = "text/javascript; charset=utf-8";

pub const FILES: [File; 6] = [
    File {
        path: "/",
        kind: "text/html; charset=utf-8",
        content: include_bytes!("../files/index.html"),
    },
    File {
        path: "/app.js",
        kind: SCRIPT,
        content: include_bytes!("../files/app.js"),
    },
    File {
        path: "/rows.js",
        kind: SCRIPT,
        content: include_bytes!("../files/rows.js"),
    },
    File {
        path: "/rules.js",
        kind: SCRIPT,
        content: include_bytes!("../files/rules.js"),
    },
    File {
        path: "/style.css",
        kind: "text/css; charset=utf-8",
        content: include_bytes!("../files/style.css"),
    },
    File {
        path: "/icon.svg",
        kind: "image/svg+xml",
        content: include_bytes!("../files/icon.svg"),
    },
];

/// The path must be exactly one that is known.
pub fn find(path: &str) -> Option<&'static File> {
    FILES.iter().find(|file| file.path == path)
}
