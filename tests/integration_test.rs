// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use automated_installation::{detect_format, AnswerFormat};

#[test]
fn detect_format_identifies_preseed_and_kickstart() {
    // Arrange
    let preseed = "d-i debian-installer/locale string en_US.UTF-8\n";
    let ks = "%packages\n@core\n%end\n";
    let autoinstall = "autoinstall:\n  version: 1\n";

    // Act & Assert
    assert_eq!(detect_format(preseed), AnswerFormat::Preseed);
    assert_eq!(detect_format(ks), AnswerFormat::Kickstart);
    assert_eq!(detect_format(autoinstall), AnswerFormat::Autoinstall);
}
