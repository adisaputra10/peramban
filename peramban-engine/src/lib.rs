//! A small web engine written from scratch in Rust.
//!
//! It reads HTML and CSS, places every box, and draws the page into memory.
//! Scripts run in V8, see [`js`], and Windows plays video and sound, see
//! [`media`]. There is no canvas or web font yet. It is an experiment beside the engine that
//! Peramban Web normally uses, not a replacement for it.
//!
//! The way of a page: [`net`] fetches it, [`html`] and [`css`] read it,
//! [`style`] works out the looks of every element, [`layout`] places them,
//! [`scene`] lists what to draw and [`paint`] draws it. [`page`] ties it together.

#![deny(unsafe_code)]

pub mod css;
pub mod dom;
pub mod font;
pub mod html;
pub mod jar;
pub mod js;
pub mod layout;
pub mod media;
pub mod net;
pub mod page;
pub mod paint;
pub mod scene;
pub mod style;
pub mod svg;
pub mod wire;
