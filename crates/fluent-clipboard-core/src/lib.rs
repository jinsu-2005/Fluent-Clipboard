//! Fluent Clipboard core clipboard capture, privacy, storage, OLE virtual file, and restoration engine.

pub mod blob_store;
pub mod clipboard_win32;
pub mod i18n;
pub mod model;
pub mod ole;
pub mod parsers;
pub mod privacy;
pub mod restore;
pub mod shell_thumb;
pub mod storage;
