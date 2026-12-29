//! A client for Windows shares (SMB 3), for Linux: mounting one there takes
//! root, connecting to one does not.
//!
//! - [`share`] is a connected share: signing in, listing, reading.
//! - [`change`] writes, renames and deletes.
//! - [`conn`] sends messages and checks the answers.
//! - [`wire`] reads and writes the parts of messages.
//! - [`crypt`] is the cryptography.
//! - [`ntlm`] is the sign-in.
//!
//! The connected shares are shown to every program of the user as folders,
//! through FUSE:
//!
//! - [`tree`] is the folder they are all in.
//! - [`worker`] answers for one share.
//! - [`nodes`] numbers the files for the kernel.
//! - [`fuse`] is the form of the kernel's questions and of the answers.
//! - [`connect`] connects shares and mounts the folder.

pub(crate) mod change;
pub(crate) mod conn;
pub(crate) mod connect;
pub(crate) mod crypt;
pub(crate) mod fuse;
pub(crate) mod nodes;
pub(crate) mod ntlm;
pub(crate) mod share;
pub(crate) mod tree;
pub(crate) mod wire;
pub(crate) mod worker;
