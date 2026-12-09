//! automated-installation — unattended-install answer-file model plus
//! backend dispatch (subiquity/calamares/debian-installer/preseed).
//!
//! Parses kickstart-style files (`%section` blocks + `directive args`),
//! detects autoinstall/preseed formats, and exposes a normalized
//! key→value view for install planning.
#![forbid(unsafe_code)]
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Command, ExitStatus};

/// Locate a backend binary on PATH or in sbin dirs.
pub fn find_backend(name: &str) -> Option<String> {
    let mut cands = vec![name.to_string()];
    for d in [
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
    ] {
        cands.push(format!("{d}/{name}"));
    }
    cands.into_iter().find(|c| PathBuf::from(c).exists())
}

/// Run backend with args.
pub fn run_backend(name: &str, args: &[OsString]) -> std::io::Result<Option<ExitStatus>> {
    match find_backend(name) {
        Some(b) => Ok(Some(Command::new(b).args(args).status()?)),
        None => Ok(None),
    }
}

// ---------- answer-file format detection ----------

/// Detected answer-file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerFormat {
    /// Kickstart/anaconda `%section` + directives.
    Kickstart,
    /// Debian autoinstall YAML (`autoinstall:` top key).
    Autoinstall,
    /// debconf-set-selections preseed (`d-i ...` lines).
    Preseed,
    /// Unrecognized.
    Unknown,
}

/// Detect format by content heuristics.
pub fn detect_format(text: &str) -> AnswerFormat {
    let mut saw_percent = false;
    let mut saw_autoinstall = false;
    let mut saw_preseed = false;
    for line in text.lines().take(200) {
        let t = line.trim_start();
        if t.starts_with('%')
            && t.len() > 1
            && t[1..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            saw_percent = true;
        }
        if t.starts_with("autoinstall:") {
            saw_autoinstall = true;
        }
        if t.starts_with("d-i ") || t.starts_with("tasksel ") {
            saw_preseed = true;
        }
    }
    if saw_autoinstall {
        AnswerFormat::Autoinstall
    } else if saw_percent {
        AnswerFormat::Kickstart
    } else if saw_preseed {
        AnswerFormat::Preseed
    } else {
        AnswerFormat::Unknown
    }
}

// ---------- kickstart model ----------

/// A `%section` block.
#[derive(Debug, Clone, PartialEq)]
pub struct KsSection {
    /// Section name without `%`, e.g. `packages`, `pre`, `post`.
    pub name: String,
    /// Raw body lines.
    pub body: Vec<String>,
}

/// A top-level kickstart directive.
#[derive(Debug, Clone, PartialEq)]
pub struct KsDirective {
    /// Directive name, e.g. `url`, `lang`, `rootpw`.
    pub name: String,
    /// `--option=value` and `--flag` options.
    pub options: BTreeMap<String, Option<String>>,
    /// Positional arguments.
    pub args: Vec<String>,
    /// Line number (1-based).
    pub line: usize,
}

impl KsDirective {
    /// Value of an option (`--name=value` or flag → `Some("1")`-like
    /// `None` means flag present; use `has_flag` for flags).
    pub fn opt(&self, name: &str) -> Option<&str> {
        self.options.get(name).and_then(|v| v.as_deref())
    }
    pub fn has_flag(&self, name: &str) -> bool {
        self.options.contains_key(name)
    }
}

/// Parsed kickstart file.
#[derive(Debug, Default)]
pub struct Kickstart {
    pub directives: Vec<KsDirective>,
    pub sections: Vec<KsSection>,
    /// `%include`/`%include` directives' path args.
    pub includes: Vec<String>,
}

impl Kickstart {
    /// All directives named `name`.
    pub fn directives_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a KsDirective> {
        self.directives.iter().filter(move |d| d.name == name)
    }

    /// First directive named `name`.
    pub fn directive(&self, name: &str) -> Option<&KsDirective> {
        self.directives.iter().find(|d| d.name == name)
    }

    /// Section by name.
    pub fn section(&self, name: &str) -> Option<&KsSection> {
        self.sections.iter().find(|s| s.name == name)
    }

    /// Entries in `%packages`: `@group` names, `-pkg` exclusions, and
    /// plain package names — in file order.
    pub fn packages(&self) -> Vec<&str> {
        self.section("packages")
            .map(|s| {
                s.body
                    .iter()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty() && !l.starts_with('#'))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Plain package names only — no `@group`/`-exclude` entries.
    pub fn package_names(&self) -> Vec<&str> {
        self.packages()
            .into_iter()
            .filter(|p| !p.starts_with('@') && !p.starts_with('-'))
            .collect()
    }

    /// `@group` names from `%packages`.
    pub fn package_groups(&self) -> Vec<&str> {
        self.packages()
            .into_iter()
            .filter(|p| p.starts_with('@'))
            .collect()
    }

    /// `-pkg` exclusions from `%packages`.
    pub fn package_excludes(&self) -> Vec<&str> {
        self.packages()
            .into_iter()
            .filter(|p| p.starts_with('-'))
            .collect()
    }

    /// `%pre`/`%post` script bodies concatenated.
    pub fn script(&self, name: &str) -> String {
        self.section(name)
            .map(|s| s.body.join("\n"))
            .unwrap_or_default()
    }
}

/// Parse a kickstart file.
pub fn parse_kickstart(text: &str) -> Kickstart {
    let mut ks = Kickstart::default();
    let mut current: Option<usize> = None; // index into sections
    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(sec) = line.strip_prefix('%') {
            // header is "%name args..." — name is first token
            let mut hdr = sec.split_whitespace();
            let Some(hname) = hdr.next() else { continue };
            let hargs: Vec<&str> = hdr.collect();
            match hname {
                "end" => {
                    current = None;
                }
                "include" => {
                    // %include takes a path/URL on the same line
                    ks.includes.push(hargs.join(" "));
                    current = None;
                }
                _ => {
                    let mut s = KsSection {
                        name: hname.to_string(),
                        body: Vec::new(),
                    };
                    // preserve header args (e.g. %packages --ignoremissing)
                    if !hargs.is_empty() {
                        s.body.push(format!("# @section-args {}", hargs.join(" ")));
                    }
                    ks.sections.push(s);
                    current = Some(ks.sections.len() - 1);
                }
            }
            continue;
        }
        if let Some(i) = current {
            ks.sections[i].body.push(line.to_string());
            continue;
        }
        // top-level directive
        let mut toks = line.split_whitespace();
        let Some(name) = toks.next() else { continue };
        let mut d = KsDirective {
            name: name.to_string(),
            options: BTreeMap::new(),
            args: Vec::new(),
            line: line_no,
        };
        for tok in toks {
            if let Some(opt) = tok.strip_prefix("--") {
                match opt.split_once('=') {
                    Some((k, v)) => {
                        d.options.insert(k.to_string(), Some(v.to_string()));
                    }
                    None => {
                        d.options.insert(opt.to_string(), None);
                    }
                }
            } else {
                d.args.push(tok.to_string());
            }
        }
        ks.directives.push(d);
    }
    ks
}

/// Validate common required kickstart pieces for a bootable install.
#[derive(Debug, Clone, PartialEq)]
pub enum KickstartIssue {
    /// No installation source (`url`, `repo`, `cdrom`, `nfs`, `harddrive`).
    MissingSource,
    /// No bootloader directive.
    MissingBootloader,
    /// No root password (`rootpw`) — locked-out root.
    MissingRootPassword,
    /// `%packages` section absent or empty.
    MissingPackages,
}

/// Static validation of a parsed kickstart.
pub fn validate(ks: &Kickstart) -> Vec<KickstartIssue> {
    let mut issues = Vec::new();
    let has_source = ks.directive("url").is_some()
        || ks.directive("repo").is_some()
        || ks.directive("cdrom").is_some()
        || ks.directive("nfs").is_some()
        || ks.directive("harddrive").is_some();
    if !has_source {
        issues.push(KickstartIssue::MissingSource);
    }
    if ks.directive("bootloader").is_none() {
        issues.push(KickstartIssue::MissingBootloader);
    }
    if ks.directive("rootpw").is_none() {
        issues.push(KickstartIssue::MissingRootPassword);
    }
    if ks.packages().is_empty() {
        issues.push(KickstartIssue::MissingPackages);
    }
    issues
}

#[cfg(test)]
mod tests {
    use super::*;

    const KS: &str = "\
# kickstart for sigmaos
url --url=https://example.com/install.iso
lang en_US.UTF-8
keyboard us
timezone UTC
rootpw --iscrypted $6$abc
auth --enableshadow --passalgo=sha512
bootloader --location=mbr --boot-drive=sda
clearpart --all --initlabel
autopart --type=lvm
%packages --ignoremissing
@core
vim-enhanced
%end
%pre
echo start
%end
%post
echo done
%end
";

    #[test]
    fn detects_kickstart() {
        assert_eq!(detect_format(KS), AnswerFormat::Kickstart);
        assert_eq!(
            detect_format("autoinstall:\n  version: 1\n"),
            AnswerFormat::Autoinstall
        );
        assert_eq!(
            detect_format("d-i debconf/priority select critical\n"),
            AnswerFormat::Preseed
        );
        assert_eq!(detect_format("hello world\n"), AnswerFormat::Unknown);
    }

    #[test]
    fn parses_directives_and_sections() {
        let ks = parse_kickstart(KS);
        assert_eq!(ks.directives.len(), 9);
        let url = ks.directive("url").unwrap();
        assert_eq!(url.opt("url"), Some("https://example.com/install.iso"));
        assert_eq!(url.args.len(), 0);
        let auth = ks.directive("auth").unwrap();
        assert!(auth.has_flag("enableshadow"));
        assert_eq!(auth.opt("passalgo"), Some("sha512"));
        assert_eq!(
            ks.packages(),
            vec!["@core".to_string(), "vim-enhanced".to_string()]
        );
        assert!(ks.script("pre").contains("echo start"));
    }

    #[test]
    fn validation_clean_file_passes() {
        let ks = parse_kickstart(KS);
        assert!(validate(&ks).is_empty());
    }

    #[test]
    fn validation_flags_missing() {
        let ks = parse_kickstart("lang en_US\n");
        let issues = validate(&ks);
        assert!(issues.contains(&KickstartIssue::MissingSource));
        assert!(issues.contains(&KickstartIssue::MissingBootloader));
        assert!(issues.contains(&KickstartIssue::MissingRootPassword));
        assert!(issues.contains(&KickstartIssue::MissingPackages));
    }
}
