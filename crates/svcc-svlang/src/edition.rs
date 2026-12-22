//! Table-driven IEEE 1364 / IEEE 1800 language edition descriptors and [`EditionPolicy`].
//!
//! Implements IEEE 1800-2023 §22.14 (`` `begin_keywords `` / `` `end_keywords ``) keyword delta
//! tables and edition/feature policy gating.
//!
//! Compile-time Cargo features (`edition-1364`, `edition-2005`, `edition-2009`, `edition-2012`,
//! `edition-2017`) form an additive compile-time floor; IEEE 1800-2023 is always enabled.
//! [`EditionPolicy`] composes that compile-time floor with a runtime edition bitmask and
//! per-feature disable mask so older editions or deprecated constructs (such as `defparam`) can
//! be retired either at compile time or per compilation unit.

use std::fmt;
use std::ops::{BitAnd, BitOr, BitOrAssign};

/// Standardized IEEE 1364 / IEEE 1800 language editions recognized by IEEE 1800-2023 §22.14.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LrmEdition {
    /// IEEE Std 1364-1995 (`"1364-1995"`).
    V1364_1995 = 0,
    /// IEEE Std 1364-2001 (`"1364-2001"`).
    V1364_2001 = 1,
    /// IEEE Std 1364-2001 excluding configuration keywords (`"1364-2001-noconfig"`).
    V1364_2001NoConfig = 2,
    /// IEEE Std 1364-2005 (`"1364-2005"`).
    V1364_2005 = 3,
    /// IEEE Std 1800-2005 (`"1800-2005"`).
    Sv2005 = 4,
    /// IEEE Std 1800-2009 (`"1800-2009"`).
    Sv2009 = 5,
    /// IEEE Std 1800-2012 (`"1800-2012"`).
    Sv2012 = 6,
    /// IEEE Std 1800-2017 (`"1800-2017"`).
    Sv2017 = 7,
    /// IEEE Std 1800-2023 (`"1800-2023"`). Always compiled in.
    Sv2023 = 8,
}

impl LrmEdition {
    /// All standardized editions in descriptor table order.
    pub const ALL: [LrmEdition; 9] = [
        LrmEdition::V1364_1995,
        LrmEdition::V1364_2001,
        LrmEdition::V1364_2001NoConfig,
        LrmEdition::V1364_2005,
        LrmEdition::Sv2005,
        LrmEdition::Sv2009,
        LrmEdition::Sv2012,
        LrmEdition::Sv2017,
        LrmEdition::Sv2023,
    ];

    /// Parses an IEEE 1800-2023 §22.14 Table 22-1 `version_specifier` string.
    pub fn from_specifier(spec: &str) -> Option<Self> {
        match spec {
            "1364-1995" => Some(Self::V1364_1995),
            "1364-2001" => Some(Self::V1364_2001),
            "1364-2001-noconfig" => Some(Self::V1364_2001NoConfig),
            "1364-2005" => Some(Self::V1364_2005),
            "1800-2005" => Some(Self::Sv2005),
            "1800-2009" => Some(Self::Sv2009),
            "1800-2012" => Some(Self::Sv2012),
            "1800-2017" => Some(Self::Sv2017),
            "1800-2023" => Some(Self::Sv2023),
            _ => None,
        }
    }

    /// Returns the IEEE 1800-2023 §22.14 `version_specifier` literal (e.g. `"1800-2023"`).
    pub const fn specifier(self) -> &'static str {
        self.descriptor().specifier
    }

    /// Returns the canonical human-readable standard name (e.g. `"IEEE 1800-2023"`).
    pub const fn canonical_name(self) -> &'static str {
        self.descriptor().canonical_name
    }

    /// Returns the unique bitmask bit for this edition.
    pub const fn bit(self) -> u16 {
        1u16 << (self as u8)
    }

    /// Returns whether support for this edition was compiled into the binary via Cargo features.
    pub const fn is_compiled_in(self) -> bool {
        match self {
            Self::V1364_1995 | Self::V1364_2001 | Self::V1364_2001NoConfig | Self::V1364_2005 => {
                cfg!(feature = "edition-1364")
            }
            Self::Sv2005 => cfg!(feature = "edition-2005"),
            Self::Sv2009 => cfg!(feature = "edition-2009"),
            Self::Sv2012 => cfg!(feature = "edition-2012"),
            Self::Sv2017 => cfg!(feature = "edition-2017"),
            Self::Sv2023 => true,
        }
    }

    /// Returns the static table descriptor for this edition.
    pub const fn descriptor(self) -> &'static EditionDescriptor {
        &EDITION_TABLE[self as usize]
    }

    /// Returns whether `ident` is a reserved keyword in this edition per IEEE 1800-2023 §22.14.
    pub fn is_keyword(self, ident: &str) -> bool {
        self.descriptor().is_keyword(ident)
    }

    /// Returns the Cargo feature flag name controlling compile-time availability, if any.
    pub const fn cargo_feature(self) -> Option<&'static str> {
        match self {
            Self::V1364_1995 | Self::V1364_2001 | Self::V1364_2001NoConfig | Self::V1364_2005 => {
                Some("edition-1364")
            }
            Self::Sv2005 => Some("edition-2005"),
            Self::Sv2009 => Some("edition-2009"),
            Self::Sv2012 => Some("edition-2012"),
            Self::Sv2017 => Some("edition-2017"),
            Self::Sv2023 => None,
        }
    }
}

impl fmt::Display for LrmEdition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.canonical_name())
    }
}

/// 64-bit capability flags representing IEEE 1364 / IEEE 1800 language features.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LrmFeature(u64);

impl LrmFeature {
    /// Empty feature set.
    pub const EMPTY: Self = Self(0);

    // IEEE 1364-1995 / 2001 / 2005 baseline capabilities
    pub const V1364_1995_BASE: Self = Self(1 << 0);
    pub const V1364_2001_ANSI_PORTS: Self = Self(1 << 1);
    pub const V1364_2001_GENERATE: Self = Self(1 << 2);
    pub const V1364_2001_CONFIG: Self = Self(1 << 3);
    pub const V1364_2005_UWIRE: Self = Self(1 << 4);

    // IEEE 1800-2005 capabilities (and deprecated legacy constructs)
    pub const SV2005_DEFPARAM: Self = Self(1 << 5);
    pub const SV2005_LOGIC_PACKED: Self = Self(1 << 6);
    pub const SV2005_PACKAGES: Self = Self(1 << 7);
    pub const SV2005_INTERFACES: Self = Self(1 << 8);
    pub const SV2005_CLASSES: Self = Self(1 << 9);
    pub const SV2005_ASSERTIONS: Self = Self(1 << 10);
    pub const SV2005_ALIAS: Self = Self(1 << 11);
    pub const SV2005_DPI_C: Self = Self(1 << 12);

    // IEEE 1800-2009 capabilities
    pub const SV2009_CHECKER: Self = Self(1 << 13);
    pub const SV2009_LET: Self = Self(1 << 14);
    pub const SV2009_UNIQUE0: Self = Self(1 << 15);
    pub const SV2009_EXPORT_PKG: Self = Self(1 << 16);
    pub const SV2009_GLOBAL_CLOCKING: Self = Self(1 << 17);
    pub const SV2009_STRONG_WEAK_SVA: Self = Self(1 << 18);

    // IEEE 1800-2012 capabilities
    pub const SV2012_INTERFACE_CLASS: Self = Self(1 << 19);
    pub const SV2012_NETTYPE: Self = Self(1 << 20);
    pub const SV2012_INTERCONNECT: Self = Self(1 << 21);
    pub const SV2012_SOFT_CONSTRAINTS: Self = Self(1 << 22);
    pub const SV2012_UNIQUE_CONSTRAINTS: Self = Self(1 << 23);

    // IEEE 1800-2017 capabilities
    pub const SV2017_DEFERRED_ASSERT_FINAL: Self = Self(1 << 24);
    pub const SV2017_STATIC_CAST_RULES: Self = Self(1 << 25);

    // IEEE 1800-2023 capabilities
    pub const SV2023_TRIPLE_QUOTE_STRINGS: Self = Self(1 << 26);
    pub const SV2023_CLASS_OVERRIDE_SPEC: Self = Self(1 << 27);
    pub const SV2023_NEW_DEFAULT: Self = Self(1 << 28);
    pub const SV2023_TYPE_OPERATOR_ENH: Self = Self(1 << 29);
    pub const SV2023_SOFT_PACKED_UNION: Self = Self(1 << 30);
    pub const SV2023_IFDEF_BOOL_OPS: Self = Self(1 << 31);

    /// Returns an empty feature set.
    pub const fn empty() -> Self {
        Self::EMPTY
    }

    /// Returns the raw 64-bit bitmask.
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Constructs a feature set from raw bits.
    pub const fn from_bits_truncate(bits: u64) -> Self {
        Self(bits & Self::ALL_KNOWN.0)
    }

    /// Returns `true` if no feature bits are set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns the bitwise union of two feature sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any bit in `other` is set in `self`.
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// All currently defined capability bits.
    pub const ALL_KNOWN: Self = FEATURES_SV2023;
}

impl BitOr for LrmFeature {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitAnd for LrmFeature {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitOrAssign for LrmFeature {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

const FEATURES_1364_1995: LrmFeature =
    LrmFeature::V1364_1995_BASE.union(LrmFeature::SV2005_DEFPARAM);

const FEATURES_1364_2001_NOCONFIG: LrmFeature = FEATURES_1364_1995
    .union(LrmFeature::V1364_2001_ANSI_PORTS)
    .union(LrmFeature::V1364_2001_GENERATE);

const FEATURES_1364_2001: LrmFeature =
    FEATURES_1364_2001_NOCONFIG.union(LrmFeature::V1364_2001_CONFIG);

const FEATURES_1364_2005: LrmFeature = FEATURES_1364_2001.union(LrmFeature::V1364_2005_UWIRE);

const FEATURES_SV2005: LrmFeature = FEATURES_1364_2005
    .union(LrmFeature::SV2005_LOGIC_PACKED)
    .union(LrmFeature::SV2005_PACKAGES)
    .union(LrmFeature::SV2005_INTERFACES)
    .union(LrmFeature::SV2005_CLASSES)
    .union(LrmFeature::SV2005_ASSERTIONS)
    .union(LrmFeature::SV2005_ALIAS)
    .union(LrmFeature::SV2005_DPI_C);

const FEATURES_SV2009: LrmFeature = FEATURES_SV2005
    .union(LrmFeature::SV2009_CHECKER)
    .union(LrmFeature::SV2009_LET)
    .union(LrmFeature::SV2009_UNIQUE0)
    .union(LrmFeature::SV2009_EXPORT_PKG)
    .union(LrmFeature::SV2009_GLOBAL_CLOCKING)
    .union(LrmFeature::SV2009_STRONG_WEAK_SVA);

const FEATURES_SV2012: LrmFeature = FEATURES_SV2009
    .union(LrmFeature::SV2012_INTERFACE_CLASS)
    .union(LrmFeature::SV2012_NETTYPE)
    .union(LrmFeature::SV2012_INTERCONNECT)
    .union(LrmFeature::SV2012_SOFT_CONSTRAINTS)
    .union(LrmFeature::SV2012_UNIQUE_CONSTRAINTS);

const FEATURES_SV2017: LrmFeature = FEATURES_SV2012
    .union(LrmFeature::SV2017_DEFERRED_ASSERT_FINAL)
    .union(LrmFeature::SV2017_STATIC_CAST_RULES);

const FEATURES_SV2023: LrmFeature = FEATURES_SV2017
    .union(LrmFeature::SV2023_TRIPLE_QUOTE_STRINGS)
    .union(LrmFeature::SV2023_CLASS_OVERRIDE_SPEC)
    .union(LrmFeature::SV2023_NEW_DEFAULT)
    .union(LrmFeature::SV2023_TYPE_OPERATOR_ENH)
    .union(LrmFeature::SV2023_SOFT_PACKED_UNION)
    .union(LrmFeature::SV2023_IFDEF_BOOL_OPS);

// =========================================================================
// Composable IEEE 1800-2023 §22.14 / Annex B Keyword Delta Groups
// Each slice is strictly sorted in ASCII lexicographical order for O(log n) lookup.
// =========================================================================

/// IEEE 1364-1995 base reserved keywords (102 entries).
pub static KW_1364_1995: &[&str] = &[
    "always",
    "and",
    "assign",
    "begin",
    "buf",
    "bufif0",
    "bufif1",
    "case",
    "casex",
    "casez",
    "cmos",
    "deassign",
    "default",
    "defparam",
    "disable",
    "edge",
    "else",
    "end",
    "endcase",
    "endfunction",
    "endmodule",
    "endprimitive",
    "endspecify",
    "endtable",
    "endtask",
    "event",
    "for",
    "force",
    "forever",
    "fork",
    "function",
    "highz0",
    "highz1",
    "if",
    "ifnone",
    "initial",
    "inout",
    "input",
    "integer",
    "join",
    "large",
    "macromodule",
    "medium",
    "module",
    "nand",
    "negedge",
    "nmos",
    "nor",
    "not",
    "notif0",
    "notif1",
    "or",
    "output",
    "parameter",
    "pmos",
    "posedge",
    "primitive",
    "pull0",
    "pull1",
    "pulldown",
    "pullup",
    "rcmos",
    "real",
    "realtime",
    "reg",
    "release",
    "repeat",
    "rnmos",
    "rpmos",
    "rtran",
    "rtranif0",
    "rtranif1",
    "scalared",
    "small",
    "specify",
    "specparam",
    "strong0",
    "strong1",
    "supply0",
    "supply1",
    "table",
    "task",
    "time",
    "tran",
    "tranif0",
    "tranif1",
    "tri",
    "tri0",
    "tri1",
    "triand",
    "trior",
    "trireg",
    "vectored",
    "wait",
    "wand",
    "weak0",
    "weak1",
    "while",
    "wire",
    "wor",
    "xnor",
    "xor",
];

/// IEEE 1364-2001 non-configuration keyword delta (11 entries).
pub static KW_1364_2001_NOCONFIG_DELTA: &[&str] = &[
    "automatic",
    "endgenerate",
    "generate",
    "genvar",
    "localparam",
    "noshowcancelled",
    "pulsestyle_ondetect",
    "pulsestyle_onevent",
    "showcancelled",
    "signed",
    "unsigned",
];

/// IEEE 1364-2001 configuration keyword delta (10 entries).
pub static KW_1364_2001_CONFIG_DELTA: &[&str] = &[
    "cell",
    "config",
    "design",
    "endconfig",
    "incdir",
    "include",
    "instance",
    "liblist",
    "library",
    "use",
];

/// IEEE 1364-2005 keyword delta (1 entry).
pub static KW_1364_2005_DELTA: &[&str] = &["uwire"];

/// IEEE 1800-2005 keyword delta (97 entries).
pub static KW_1800_2005_DELTA: &[&str] = &[
    "alias",
    "always_comb",
    "always_ff",
    "always_latch",
    "assert",
    "assume",
    "before",
    "bind",
    "bins",
    "binsof",
    "bit",
    "break",
    "byte",
    "chandle",
    "class",
    "clocking",
    "const",
    "constraint",
    "context",
    "continue",
    "cover",
    "covergroup",
    "coverpoint",
    "cross",
    "dist",
    "do",
    "endclass",
    "endclocking",
    "endgroup",
    "endinterface",
    "endpackage",
    "endprogram",
    "endproperty",
    "endsequence",
    "enum",
    "expect",
    "export",
    "extends",
    "extern",
    "final",
    "first_match",
    "foreach",
    "forkjoin",
    "iff",
    "ignore_bins",
    "illegal_bins",
    "import",
    "inside",
    "int",
    "interface",
    "intersect",
    "join_any",
    "join_none",
    "local",
    "logic",
    "longint",
    "matches",
    "modport",
    "new",
    "null",
    "package",
    "packed",
    "priority",
    "program",
    "property",
    "protected",
    "pure",
    "rand",
    "randc",
    "randcase",
    "randsequence",
    "ref",
    "return",
    "sequence",
    "shortint",
    "shortreal",
    "solve",
    "static",
    "string",
    "struct",
    "super",
    "tagged",
    "this",
    "throughout",
    "timeprecision",
    "timeunit",
    "type",
    "typedef",
    "union",
    "unique",
    "var",
    "virtual",
    "void",
    "wait_order",
    "wildcard",
    "with",
    "within",
];

/// IEEE 1800-2009 keyword delta (23 entries).
pub static KW_1800_2009_DELTA: &[&str] = &[
    "accept_on",
    "checker",
    "endchecker",
    "eventually",
    "global",
    "implies",
    "let",
    "nexttime",
    "reject_on",
    "restrict",
    "s_always",
    "s_eventually",
    "s_nexttime",
    "s_until",
    "s_until_with",
    "strong",
    "sync_accept_on",
    "sync_reject_on",
    "unique0",
    "until",
    "until_with",
    "untyped",
    "weak",
];

/// IEEE 1800-2012 keyword delta (4 entries).
pub static KW_1800_2012_DELTA: &[&str] = &["implements", "interconnect", "nettype", "soft"];

/// IEEE 1800-2017 keyword delta (0 entries; no new reserved keywords).
pub static KW_1800_2017_DELTA: &[&str] = &[];

/// IEEE 1800-2023 keyword delta (0 entries; new constructs reuse existing keywords).
pub static KW_1800_2023_DELTA: &[&str] = &[];

static GROUPS_1364_1995: &[&[&str]] = &[KW_1364_1995];
static GROUPS_1364_2001_NOCONFIG: &[&[&str]] = &[KW_1364_1995, KW_1364_2001_NOCONFIG_DELTA];
static GROUPS_1364_2001: &[&[&str]] = &[
    KW_1364_1995,
    KW_1364_2001_NOCONFIG_DELTA,
    KW_1364_2001_CONFIG_DELTA,
];
static GROUPS_1364_2005: &[&[&str]] = &[
    KW_1364_1995,
    KW_1364_2001_NOCONFIG_DELTA,
    KW_1364_2001_CONFIG_DELTA,
    KW_1364_2005_DELTA,
];
static GROUPS_1800_2005: &[&[&str]] = &[
    KW_1364_1995,
    KW_1364_2001_NOCONFIG_DELTA,
    KW_1364_2001_CONFIG_DELTA,
    KW_1364_2005_DELTA,
    KW_1800_2005_DELTA,
];
static GROUPS_1800_2009: &[&[&str]] = &[
    KW_1364_1995,
    KW_1364_2001_NOCONFIG_DELTA,
    KW_1364_2001_CONFIG_DELTA,
    KW_1364_2005_DELTA,
    KW_1800_2005_DELTA,
    KW_1800_2009_DELTA,
];
static GROUPS_1800_2012: &[&[&str]] = &[
    KW_1364_1995,
    KW_1364_2001_NOCONFIG_DELTA,
    KW_1364_2001_CONFIG_DELTA,
    KW_1364_2005_DELTA,
    KW_1800_2005_DELTA,
    KW_1800_2009_DELTA,
    KW_1800_2012_DELTA,
];
static GROUPS_1800_2017: &[&[&str]] = &[
    KW_1364_1995,
    KW_1364_2001_NOCONFIG_DELTA,
    KW_1364_2001_CONFIG_DELTA,
    KW_1364_2005_DELTA,
    KW_1800_2005_DELTA,
    KW_1800_2009_DELTA,
    KW_1800_2012_DELTA,
    KW_1800_2017_DELTA,
];
static GROUPS_1800_2023: &[&[&str]] = &[
    KW_1364_1995,
    KW_1364_2001_NOCONFIG_DELTA,
    KW_1364_2001_CONFIG_DELTA,
    KW_1364_2005_DELTA,
    KW_1800_2005_DELTA,
    KW_1800_2009_DELTA,
    KW_1800_2012_DELTA,
    KW_1800_2017_DELTA,
    KW_1800_2023_DELTA,
];

/// Table-driven metadata descriptor for a single IEEE 1364 / IEEE 1800 edition.
#[derive(Clone, Copy, Debug)]
pub struct EditionDescriptor {
    pub edition: LrmEdition,
    pub specifier: &'static str,
    pub canonical_name: &'static str,
    pub features: LrmFeature,
    pub keyword_groups: &'static [&'static [&'static str]],
}

impl EditionDescriptor {
    /// Returns `true` if `ident` is a reserved keyword in this edition.
    pub fn is_keyword(&self, ident: &str) -> bool {
        self.keyword_groups
            .iter()
            .any(|group| group.binary_search(&ident).is_ok())
    }

    /// Returns the total number of reserved keywords defined by this edition.
    pub fn keyword_count(&self) -> usize {
        self.keyword_groups.iter().map(|g| g.len()).sum()
    }
}

/// Static table of all IEEE 1364 / IEEE 1800 editions indexed by `LrmEdition as usize`.
pub static EDITION_TABLE: [EditionDescriptor; 9] = [
    EditionDescriptor {
        edition: LrmEdition::V1364_1995,
        specifier: "1364-1995",
        canonical_name: "IEEE 1364-1995",
        features: FEATURES_1364_1995,
        keyword_groups: GROUPS_1364_1995,
    },
    EditionDescriptor {
        edition: LrmEdition::V1364_2001,
        specifier: "1364-2001",
        canonical_name: "IEEE 1364-2001",
        features: FEATURES_1364_2001,
        keyword_groups: GROUPS_1364_2001,
    },
    EditionDescriptor {
        edition: LrmEdition::V1364_2001NoConfig,
        specifier: "1364-2001-noconfig",
        canonical_name: "IEEE 1364-2001 (noconfig)",
        features: FEATURES_1364_2001_NOCONFIG,
        keyword_groups: GROUPS_1364_2001_NOCONFIG,
    },
    EditionDescriptor {
        edition: LrmEdition::V1364_2005,
        specifier: "1364-2005",
        canonical_name: "IEEE 1364-2005",
        features: FEATURES_1364_2005,
        keyword_groups: GROUPS_1364_2005,
    },
    EditionDescriptor {
        edition: LrmEdition::Sv2005,
        specifier: "1800-2005",
        canonical_name: "IEEE 1800-2005",
        features: FEATURES_SV2005,
        keyword_groups: GROUPS_1800_2005,
    },
    EditionDescriptor {
        edition: LrmEdition::Sv2009,
        specifier: "1800-2009",
        canonical_name: "IEEE 1800-2009",
        features: FEATURES_SV2009,
        keyword_groups: GROUPS_1800_2009,
    },
    EditionDescriptor {
        edition: LrmEdition::Sv2012,
        specifier: "1800-2012",
        canonical_name: "IEEE 1800-2012",
        features: FEATURES_SV2012,
        keyword_groups: GROUPS_1800_2012,
    },
    EditionDescriptor {
        edition: LrmEdition::Sv2017,
        specifier: "1800-2017",
        canonical_name: "IEEE 1800-2017",
        features: FEATURES_SV2017,
        keyword_groups: GROUPS_1800_2017,
    },
    EditionDescriptor {
        edition: LrmEdition::Sv2023,
        specifier: "1800-2023",
        canonical_name: "IEEE 1800-2023",
        features: FEATURES_SV2023,
        keyword_groups: GROUPS_1800_2023,
    },
];

const ALL_EDITIONS_MASK: u16 = (1u16 << 9) - 1;

/// Strategy governing which IEEE 1364 / IEEE 1800 editions and capabilities are permitted.
///
/// Honors both the compile-time Cargo edition feature floor (`edition-1364` .. `edition-2017`)
/// and runtime edition/feature restrictions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditionPolicy {
    enabled_editions: u16,
    disabled_features: LrmFeature,
    default_edition: LrmEdition,
}

impl Default for EditionPolicy {
    fn default() -> Self {
        Self::all()
    }
}

impl EditionPolicy {
    /// Permits all compiled-in editions with IEEE 1800-2023 as the default top-level edition.
    pub const fn all() -> Self {
        Self {
            enabled_editions: ALL_EDITIONS_MASK,
            disabled_features: LrmFeature::EMPTY,
            default_edition: LrmEdition::Sv2023,
        }
    }

    /// Permits `min` and all newer compiled-in editions, retiring every edition older than `min`.
    pub const fn min_edition(min: LrmEdition) -> Self {
        Self::all().disable_older_than(min)
    }

    /// Permits exclusively `ed` (provided `ed` is compiled in) and sets it as the default edition.
    pub const fn only(ed: LrmEdition) -> Self {
        Self {
            enabled_editions: ed.bit(),
            disabled_features: LrmFeature::EMPTY,
            default_edition: ed,
        }
    }

    /// Permits exclusively IEEE 1800-2023.
    pub const fn sv2023_only() -> Self {
        Self::only(LrmEdition::Sv2023)
    }

    /// Sets the default top-level edition active outside `` `begin_keywords `` regions.
    pub const fn with_default_edition(mut self, ed: LrmEdition) -> Self {
        self.default_edition = ed;
        self
    }

    /// Returns the default top-level edition for sources without `` `begin_keywords ``.
    pub const fn default_edition(&self) -> LrmEdition {
        self.default_edition
    }

    /// Enables `ed` in the runtime bitmask (still subject to compile-time Cargo features).
    pub const fn enable(mut self, ed: LrmEdition) -> Self {
        self.enabled_editions |= ed.bit();
        self
    }

    /// Disables `ed` in the runtime bitmask.
    pub const fn disable(mut self, ed: LrmEdition) -> Self {
        self.enabled_editions &= !ed.bit();
        self
    }

    /// Disables every edition strictly older than `min`.
    pub const fn disable_older_than(mut self, min: LrmEdition) -> Self {
        let min_idx = min as u8;
        let mut idx = 0u8;
        while idx < min_idx {
            self.enabled_editions &= !(1u16 << idx);
            idx += 1;
        }
        self
    }

    /// Disables one or more [`LrmFeature`] capability flags across all editions.
    pub const fn disable_feature(mut self, feat: LrmFeature) -> Self {
        self.disabled_features = self.disabled_features.union(feat);
        self
    }

    /// Returns `true` if `ed` is both compiled into the binary and enabled by this policy.
    pub const fn is_edition_enabled(&self, ed: LrmEdition) -> bool {
        ed.is_compiled_in() && (self.enabled_editions & ed.bit()) != 0
    }

    /// Returns `true` if `ed` is enabled and `feat` is both defined by `ed` and not disabled by policy.
    pub const fn supports(&self, ed: LrmEdition, feat: LrmFeature) -> bool {
        self.is_edition_enabled(ed)
            && ed.descriptor().features.contains(feat)
            && !self.disabled_features.intersects(feat)
    }

    /// Validates SystemVerilog source text against this [`EditionPolicy`].
    ///
    /// Scans the source lexically (skipping `//` and `/* ... */` comments, normal and
    /// triple-quoted string literals, and escaped identifiers):
    /// - Evaluates `` `begin_keywords "<spec>" `` / `` `end_keywords `` per IEEE 1800-2023 §22.14,
    ///   rejecting unknown specifiers or editions retired at compile time or by this policy.
    /// - Checks policy-disabled feature constructs against the active edition on the stack
    ///   (for example, `defparam` when [`LrmFeature::SV2005_DEFPARAM`] is disabled).
    pub fn validate_source(&self, source: &str) -> Result<(), String> {
        if !self.is_edition_enabled(self.default_edition) {
            return Err(format!(
                "IEEE 1800-2023 §22.14 edition policy error: default edition \"{}\" ({}) is {}",
                self.default_edition.specifier(),
                self.default_edition.canonical_name(),
                edition_disabled_reason(self.default_edition),
            ));
        }

        let bytes = source.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;
        let mut line = 1u32;
        let mut stack: Vec<LrmEdition> = vec![self.default_edition];
        let mut prev_non_ws: u8 = 0;

        while i < len {
            let b = bytes[i];

            if b == b'\n' {
                line += 1;
                i += 1;
                continue;
            }

            if b.is_ascii_whitespace() {
                i += 1;
                continue;
            }

            // Line comment `// ...`
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }

            // Block comment `/* ... */`
            if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
                i = (i + 2).min(len);
                continue;
            }

            // Triple-quoted string literal `"""..."""` (IEEE 1800-2023 §5.9)
            if b == b'"' && i + 2 < len && bytes[i + 1] == b'"' && bytes[i + 2] == b'"' {
                let active_ed = *stack.last().unwrap_or(&self.default_edition);
                if self
                    .disabled_features
                    .contains(LrmFeature::SV2023_TRIPLE_QUOTE_STRINGS)
                    && !self.supports(active_ed, LrmFeature::SV2023_TRIPLE_QUOTE_STRINGS)
                {
                    return Err(format!(
                        "line {line}: IEEE 1800-2023 §5.9 / §22.14 policy error: triple-quoted string literal is disabled under active EditionPolicy (edition \"{}\")",
                        active_ed.specifier()
                    ));
                }
                i += 3;
                while i < len {
                    if bytes[i] == b'\\' && i + 1 < len {
                        if bytes[i + 1] == b'\n' {
                            line += 1;
                        }
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"'
                        && i + 2 < len
                        && bytes[i + 1] == b'"'
                        && bytes[i + 2] == b'"'
                    {
                        i += 3;
                        break;
                    }
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
                prev_non_ws = b'"';
                continue;
            }

            // Single-line string literal `"..."`
            if b == b'"' {
                i += 1;
                while i < len {
                    if bytes[i] == b'\\' && i + 1 < len {
                        if bytes[i + 1] == b'\n' {
                            line += 1;
                        }
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'"' {
                        i += 1;
                        break;
                    }
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
                prev_non_ws = b'"';
                continue;
            }

            // Escaped identifier `\foo ` (IEEE 1800-2023 §5.6.1)
            if b == b'\\' {
                i += 1;
                while i < len && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                prev_non_ws = b'a';
                continue;
            }

            // Compiler directives (IEEE 1800-2023 §22)
            if b == b'`' {
                let dir_line = line;
                i += 1;
                let start = i;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                let directive = &source[start..i];
                if directive == "begin_keywords" {
                    skip_ws_and_comments(bytes, &mut i, &mut line);
                    if i < len && bytes[i] == b'"' {
                        i += 1;
                        let spec_start = i;
                        while i < len && bytes[i] != b'"' && bytes[i] != b'\n' {
                            i += 1;
                        }
                        let spec = &source[spec_start..i];
                        if i < len && bytes[i] == b'"' {
                            i += 1;
                        }
                        let ed = LrmEdition::from_specifier(spec).ok_or_else(|| {
                            format!(
                                "line {dir_line}: IEEE 1800-2023 §22.14 error: unknown `begin_keywords version specifier \"{spec}\""
                            )
                        })?;
                        if !self.is_edition_enabled(ed) {
                            return Err(format!(
                                "line {dir_line}: IEEE 1800-2023 §22.14 edition policy error: `begin_keywords \"{}\" ({}) is {}",
                                ed.specifier(),
                                ed.canonical_name(),
                                edition_disabled_reason(ed),
                            ));
                        }
                        stack.push(ed);
                    }
                } else if directive == "end_keywords" && stack.len() > 1 {
                    stack.pop();
                }
                prev_non_ws = b'`';
                continue;
            }

            // Plain identifier / keyword
            if is_ident_start(b) {
                let tok_line = line;
                let start = i;
                i += 1;
                while i < len && is_ident_continue(bytes[i]) {
                    i += 1;
                }
                let ident = &source[start..i];
                let member_access = prev_non_ws == b'.' || prev_non_ws == b'$';
                if !member_access && !self.disabled_features.is_empty() {
                    let active_ed = *stack.last().unwrap_or(&self.default_edition);
                    if active_ed.is_keyword(ident) {
                        if let Some((feat, label, clause)) = gated_keyword_feature(ident) {
                            if !self.supports(active_ed, feat) {
                                return Err(format!(
                                    "line {tok_line}: IEEE 1800-2023 {clause} / §22.14 edition policy error: `{ident}` ({label}) is disabled under active EditionPolicy (edition \"{}\")",
                                    active_ed.specifier()
                                ));
                            }
                        }
                    }
                }
                prev_non_ws = b'a';
                continue;
            }

            prev_non_ws = b;
            i += 1;
        }

        Ok(())
    }
}

fn edition_disabled_reason(ed: LrmEdition) -> String {
    if !ed.is_compiled_in() {
        match ed.cargo_feature() {
            Some(feat) => {
                format!("retired at compile time (Cargo feature `{feat}` is not enabled)")
            }
            None => "retired at compile time".to_string(),
        }
    } else {
        "disabled by active EditionPolicy".to_string()
    }
}

fn gated_keyword_feature(ident: &str) -> Option<(LrmFeature, &'static str, &'static str)> {
    match ident {
        "defparam" => Some((
            LrmFeature::SV2005_DEFPARAM,
            "SV2005_DEFPARAM",
            "§23.10.1 / Annex C.4.1",
        )),
        "checker" => Some((LrmFeature::SV2009_CHECKER, "SV2009_CHECKER", "§17")),
        "let" => Some((LrmFeature::SV2009_LET, "SV2009_LET", "§11.12")),
        "unique0" => Some((
            LrmFeature::SV2009_UNIQUE0,
            "SV2009_UNIQUE0",
            "§12.4.2 / §12.5.3",
        )),
        "implements" => Some((
            LrmFeature::SV2012_INTERFACE_CLASS,
            "SV2012_INTERFACE_CLASS",
            "§8.26",
        )),
        "nettype" => Some((LrmFeature::SV2012_NETTYPE, "SV2012_NETTYPE", "§6.6.7")),
        "interconnect" => Some((
            LrmFeature::SV2012_INTERCONNECT,
            "SV2012_INTERCONNECT",
            "§6.6.8",
        )),
        "soft" => Some((
            LrmFeature::SV2012_SOFT_CONSTRAINTS,
            "SV2012_SOFT_CONSTRAINTS",
            "§18.5.14",
        )),
        _ => None,
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn skip_ws_and_comments(bytes: &[u8], i: &mut usize, line: &mut u32) {
    let len = bytes.len();
    while *i < len {
        let b = bytes[*i];
        if b == b'\n' {
            *line += 1;
            *i += 1;
        } else if b.is_ascii_whitespace() {
            *i += 1;
        } else if b == b'/' && *i + 1 < len && bytes[*i + 1] == b'/' {
            *i += 2;
            while *i < len && bytes[*i] != b'\n' {
                *i += 1;
            }
        } else if b == b'/' && *i + 1 < len && bytes[*i + 1] == b'*' {
            *i += 2;
            while *i + 1 < len && !(bytes[*i] == b'*' && bytes[*i + 1] == b'/') {
                if bytes[*i] == b'\n' {
                    *line += 1;
                }
                *i += 1;
            }
            *i = (*i + 2).min(len);
        } else {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn edition_table_invariants_and_keyword_deltas() {
        // Every enum discriminant matches its index in EDITION_TABLE and round-trips its specifier.
        for ed in LrmEdition::ALL {
            let desc = ed.descriptor();
            assert_eq!(desc.edition, ed);
            assert_eq!(LrmEdition::from_specifier(desc.specifier), Some(ed));
            assert_eq!(ed.specifier(), desc.specifier);
            assert_eq!(ed.canonical_name(), desc.canonical_name);
        }
        assert_eq!(LrmEdition::from_specifier("1800-1999"), None);

        // All delta slices are strictly sorted and pairwise disjoint.
        let all_deltas: [&[&str]; 9] = [
            KW_1364_1995,
            KW_1364_2001_NOCONFIG_DELTA,
            KW_1364_2001_CONFIG_DELTA,
            KW_1364_2005_DELTA,
            KW_1800_2005_DELTA,
            KW_1800_2009_DELTA,
            KW_1800_2012_DELTA,
            KW_1800_2017_DELTA,
            KW_1800_2023_DELTA,
        ];
        let mut seen = BTreeSet::new();
        for group in all_deltas {
            for win in group.windows(2) {
                assert!(
                    win[0] < win[1],
                    "keyword delta slice not strictly sorted: {:?} vs {:?}",
                    win[0],
                    win[1]
                );
            }
            for &kw in group {
                assert!(
                    seen.insert(kw),
                    "duplicate keyword across delta groups: {kw}"
                );
            }
        }

        // IEEE 1800-2023 §22.14 keyword isolation checks:
        assert!(LrmEdition::V1364_2001.is_keyword("config"));
        assert!(!LrmEdition::V1364_2001NoConfig.is_keyword("config"));
        assert!(!LrmEdition::Sv2005.is_keyword("checker"));
        assert!(!LrmEdition::Sv2005.is_keyword("let"));
        assert!(!LrmEdition::Sv2005.is_keyword("unique0"));
        assert!(LrmEdition::Sv2009.is_keyword("checker"));
        assert!(LrmEdition::Sv2009.is_keyword("let"));
        assert!(LrmEdition::Sv2009.is_keyword("unique0"));
        assert!(!LrmEdition::Sv2009.is_keyword("implements"));
        assert!(!LrmEdition::Sv2009.is_keyword("nettype"));
        assert!(!LrmEdition::Sv2009.is_keyword("interconnect"));
        assert!(!LrmEdition::Sv2009.is_keyword("soft"));
        assert!(LrmEdition::Sv2012.is_keyword("implements"));
        assert!(LrmEdition::Sv2012.is_keyword("nettype"));
        assert!(LrmEdition::Sv2012.is_keyword("interconnect"));
        assert!(LrmEdition::Sv2012.is_keyword("soft"));
        assert_eq!(LrmEdition::Sv2023.descriptor().keyword_count(), 248);
    }

    #[test]
    fn edition_policy_compile_time_floor_and_runtime_retirement() {
        let all = EditionPolicy::all();
        // 1800-2023 is unconditionally compiled in and enabled by `EditionPolicy::all()`.
        assert!(LrmEdition::Sv2023.is_compiled_in());
        assert!(all.is_edition_enabled(LrmEdition::Sv2023));

        // Compile-time Cargo feature gates match `is_compiled_in()` and `is_edition_enabled()`.
        assert_eq!(
            all.is_edition_enabled(LrmEdition::V1364_1995),
            cfg!(feature = "edition-1364")
        );
        assert_eq!(
            all.is_edition_enabled(LrmEdition::Sv2005),
            cfg!(feature = "edition-2005")
        );
        assert_eq!(
            all.is_edition_enabled(LrmEdition::Sv2009),
            cfg!(feature = "edition-2009")
        );
        assert_eq!(
            all.is_edition_enabled(LrmEdition::Sv2012),
            cfg!(feature = "edition-2012")
        );
        assert_eq!(
            all.is_edition_enabled(LrmEdition::Sv2017),
            cfg!(feature = "edition-2017")
        );

        // Under `--no-default-features --features edition-2012,edition-2017`, pre-2012 editions
        // are retired at compile time even under `EditionPolicy::all()`.
        let sv2005_src = "`begin_keywords \"1800-2005\"\nmodule m; endmodule\n`end_keywords\n";
        if cfg!(feature = "edition-2005") {
            assert!(all.validate_source(sv2005_src).is_ok());
        } else {
            let err = all
                .validate_source(sv2005_src)
                .expect_err("compile-time retired 1800-2005 must fail validation");
            assert!(err.contains("22.14"), "err: {err}");
            assert!(err.contains("retired at compile time"), "err: {err}");
        }

        // Runtime retirement via `min_edition`, `sv2023_only`, `disable`, and `disable_feature`.
        let p_min_2012 = EditionPolicy::min_edition(LrmEdition::Sv2012);
        assert!(!p_min_2012.is_edition_enabled(LrmEdition::V1364_2005));
        assert!(!p_min_2012.is_edition_enabled(LrmEdition::Sv2005));
        assert!(!p_min_2012.is_edition_enabled(LrmEdition::Sv2009));
        assert_eq!(
            p_min_2012.is_edition_enabled(LrmEdition::Sv2012),
            cfg!(feature = "edition-2012")
        );
        assert!(p_min_2012.is_edition_enabled(LrmEdition::Sv2023));
        assert!(p_min_2012.validate_source(sv2005_src).is_err());

        let p_2023 = EditionPolicy::sv2023_only();
        assert!(!p_2023.is_edition_enabled(LrmEdition::Sv2017));
        assert!(p_2023.is_edition_enabled(LrmEdition::Sv2023));

        let p_no_defparam = EditionPolicy::all().disable_feature(LrmFeature::SV2005_DEFPARAM);
        assert!(!p_no_defparam.supports(LrmEdition::Sv2023, LrmFeature::SV2005_DEFPARAM));
        let defparam_src = "module top; sub u(); defparam u.W = 8; endmodule\n";
        let err = p_no_defparam
            .validate_source(defparam_src)
            .expect_err("defparam must be rejected when SV2005_DEFPARAM is disabled");
        assert!(err.contains("SV2005_DEFPARAM"), "err: {err}");

        // Comments, string literals, and escaped identifiers must never trigger false positives.
        let benign_src = r#"
// `begin_keywords "1800-2005"
/* defparam u.W = 8; */
module ok;
    localparam string S = "`begin_keywords \"1800-2005\" defparam";
    localparam string T = """
`begin_keywords "1800-2005"
defparam u.W = 4;
""";
    logic \defparam ;
endmodule
"#;
        assert!(p_2023
            .disable_feature(LrmFeature::SV2005_DEFPARAM)
            .validate_source(benign_src)
            .is_ok());
    }
}
