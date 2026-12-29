//! Gets images worked on. It finds the images in the folders the user
//! added, checks and opens each one for a worker plugin, keeps the model
//! files, and decides what is worked on next and what happens to an answer.
//! The service runs the workers and passes the messages.

pub mod folders;
pub mod hand;
pub mod queue;
