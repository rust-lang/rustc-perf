#![allow(dead_code)]

// Reduced reproducers for past trait solver performance regressions.

mod issue_158176_alias_cycles;
mod issue_158643_param_env;
mod issue_159933;
mod issue_161748_nested_goals;
mod issue_254_c2e;
mod issue_267_opaque_blowup;
