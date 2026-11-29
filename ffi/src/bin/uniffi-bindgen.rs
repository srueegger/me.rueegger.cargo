// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Generates the Swift bindings: `cargo run -p cargo-ffi --bin uniffi-bindgen -- generate ...`

fn main() {
    uniffi::uniffi_bindgen_main()
}
