//! qshare's logic, without any UI: smb.conf and fstab editing that keeps everything it
//! doesn't touch, the share and user model, the doctor, LAN discovery, mounts, distro
//! detection, and root steps described as data (`plan::Op`) for a frontend to carry out.
#![forbid(unsafe_code)]

pub mod client;
pub mod conf;
pub mod doctor;
pub mod fstab;
pub mod plan;
pub mod server;
pub mod service;
pub mod sys;
