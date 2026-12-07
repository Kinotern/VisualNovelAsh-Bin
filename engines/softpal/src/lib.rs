//! Amuse Craft / Softpal 的 PAC 封包及 PGD 图像浏览。

#[macro_use]
extern crate vnab_core;

pub mod ani;
pub mod dat;
pub mod engine;
pub mod gallery;
pub mod game;
pub mod pac;
pub mod pgd;
pub mod script;

#[cfg(test)]
mod smoke;
