//! This file contains an exhaustive list of all compile-time benchmarks
//! located in the `collector/compile-benchmarks` directory that are benchmarked in production.
//! If new benchmarks are added/removed, they have to also be added/removed here, and in
//! the [super::get_benchmark_sets_for_target] function.

// Stable benchmarks
pub const CARGO: &str = "cargo";
pub const ENCODING: &str = "encoding";
pub const FUTURES: &str = "futures";
pub const HTML5EVER: &str = "html5ever";
pub const INFLATE: &str = "inflate";
pub const PISTON_IMAGE: &str = "piston-image";
pub const REGEX: &str = "regex";
pub const SYN: &str = "syn";
pub const TOKIO_WEBPUSH_SIMPLE: &str = "tokio-webpush-simple";

// Non-stable benchmarks
pub const AWAIT_CALL_TREE: &str = "await-call-tree";
pub const BITMAPS_3_2_1: &str = "bitmaps-3.2.1";
pub const BITMAPS_3_2_1_OLD_SOLVER: &str = "bitmaps-3.2.1-old-solver";
pub const CARGO_0_101_0: &str = "cargo-0.101.0";
pub const CLAP_DERIVE_4_5_32: &str = "clap_derive-4.5.32";
pub const CLAP_DERIVE_4_5_32_NLL: &str = "clap_derive-4.5.32-nll";
pub const COERCIONS: &str = "coercions";
pub const CRANELIFT_CODEGEN_0_119_0: &str = "cranelift-codegen-0.119.0";
pub const CTFE_STRESS_5: &str = "ctfe-stress-5";
pub const DEEP_VECTOR: &str = "deep-vector";
pub const DEEPLY_NESTED_MULTI: &str = "deeply-nested-multi";
pub const DEEPLY_NESTED_MULTI_OLD_SOLVER: &str = "deeply-nested-multi-old-solver";
pub const DERIVE_STRESS: &str = "derive-stress";
pub const DEREF_SIDEBAR_STRESS: &str = "deref-sidebar-stress";
pub const DIESEL_2_2_10: &str = "diesel-2.2.10";
pub const DIESEL_2_2_10_OLD_SOLVER: &str = "diesel-2.2.10-old-solver";
pub const EXTERNS: &str = "externs";
pub const EZA_0_21_2: &str = "eza-0.21.2";
pub const HELLOWORLD: &str = "helloworld";
pub const HELLOWORLD_TINY: &str = "helloworld-tiny";
pub const HTML5EVER_0_31_0: &str = "html5ever-0.31.0";
pub const HTML5EVER_0_31_0_OLD_SOLVER: &str = "html5ever-0.31.0-old-solver";
pub const HYPER_1_6_0: &str = "hyper-1.6.0";
pub const IMAGE_0_25_6: &str = "image-0.25.6";
pub const INCLUDE_BLOB: &str = "include-blob";
pub const ISSUE_46449: &str = "issue-46449";
pub const ISSUE_88862: &str = "issue-88862";
pub const LARGE_WORKSPACE: &str = "large-workspace";
pub const LIBC_0_2_172: &str = "libc-0.2.172";
pub const MANY_ASSOC_ITEMS: &str = "many-assoc-items";
pub const ENUM_STRESS: &str = "enum-stress";
pub const MIR_PATCH_STRESS: &str = "mir-patch-stress";
pub const NALGEBRA_0_33_0: &str = "nalgebra-0.33.0";
pub const NALGEBRA_0_33_0_OLD_SOLVER: &str = "nalgebra-0.33.0-old-solver";
pub const NESTED_CLOSURE_OUTLIVES: &str = "nested-closure-outlives";
pub const TRAIT_SOLVER_STRESS: &str = "trait-solver-stress";
pub const PROJECTION_CACHING: &str = "projection-caching";
pub const REGEX_AUTOMATA_0_4_8: &str = "regex-automata-0.4.8";
pub const REGRESSION_31157: &str = "regression-31157";
pub const RIPGREP_14_1_1: &str = "ripgrep-14.1.1";
pub const RIPGREP_14_1_1_NLL: &str = "ripgrep-14.1.1-nll";
pub const RIPGREP_14_1_1_TINY: &str = "ripgrep-14.1.1-tiny";
pub const SERDE_1_0_219: &str = "serde-1.0.219";
pub const SERDE_1_0_219_OLD_SOLVER: &str = "serde-1.0.219-old-solver";
pub const SERDE_1_0_219_NLL: &str = "serde-1.0.219-nll";
pub const SERDE_DERIVE_1_0_219: &str = "serde_derive-1.0.219";
pub const STM32F4_0_15_1: &str = "stm32f4-0.15.1";
pub const SYN_2_0_101: &str = "syn-2.0.101";
pub const SYN_2_0_101_OLD_SOLVER: &str = "syn-2.0.101-old-solver";
pub const TOKEN_STREAM_STRESS: &str = "token-stream-stress";
pub const TOKIO_1_53_1: &str = "tokio-1.53.1";
pub const TT_MUNCHER: &str = "tt-muncher";
pub const TUPLE_STRESS: &str = "tuple-stress";
pub const TYPENUM_1_18_0: &str = "typenum-1.18.0";
pub const TYPENUM_1_18_0_OLD_SOLVER: &str = "typenum-1.18.0-old-solver";
pub const UCD: &str = "ucd";
pub const UNICODE_NORMALIZATION_0_1_24: &str = "unicode-normalization-0.1.24";
pub const UNIFY_LINEARLY: &str = "unify-linearly";
pub const UNUSED_WARNINGS: &str = "unused-warnings";
pub const WF_PROJECTION_STRESS_65510: &str = "wf-projection-stress-65510";
pub const WG_GRAMMAR: &str = "wg-grammar";
pub const WG_GRAMMAR_OLD_SOLVER: &str = "wg-grammar-old-solver";
