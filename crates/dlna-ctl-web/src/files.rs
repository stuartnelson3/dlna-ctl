//! The files of the page. They are a part of the program, so no request
//! reaches the file system.

#[derive(Debug, PartialEq, Eq)]
pub struct File {
    pub path: &'static str,
    pub kind: &'static str,
    pub content: &'static [u8],
}

pub const FILES: [File; 1] = [File {
    path: "/",
    kind: "text/html; charset=utf-8",
    content: include_bytes!("../files/index.html"),
}];

/// The path must be exactly one that is known.
pub fn find(path: &str) -> Option<&'static File> {
    FILES.iter().find(|file| file.path == path)
}
