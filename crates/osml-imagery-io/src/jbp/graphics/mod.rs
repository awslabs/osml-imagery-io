//! Graphics segment support for JBP/NITF files.
//!
//! This module provides typed access to graphic segment subheaders and metadata.
//! Graphic segments contain CGM (Computer Graphics Metafile) vector graphics data
//! with associated metadata for display layering and positioning.
//!
//! # Key Components
//!
//! - [`GraphicSubheaderFacade`] - Typed access to graphic subheader fields

mod facade;

pub use facade::GraphicSubheaderFacade;
