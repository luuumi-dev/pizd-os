#![allow(dead_code)]
// Проверяет, что контракт ABI согласован сам с собой и что пользовательская
// библиотека видит те же номера, что и ядро (оба включают один и тот же abi.rs).

#[path = "../abi.rs"]
mod abi;

use abi::*;
use std::collections::HashSet;

#[test]
fn numbers_and_names_are_unique() {
    let mut nums = HashSet::new();
    let mut names = HashSet::new();
    for spec in SYSCALLS {
        assert!(nums.insert(spec.num), "duplicate syscall number {}", spec.num);
        assert!(names.insert(spec.name), "duplicate syscall name {}", spec.name);
    }
}

#[test]
fn numbering_stays_inside_declared_ranges() {
    for spec in SYSCALLS {
        let ok = spec.num <= 255;
        assert!(ok, "{} uses reserved range: {}", spec.name, spec.num);
        if spec.num >= 128 {
            // Расширения не должны занимать место в ядре ABI.
            assert!(
                matches!(spec.name, "ps" | "list" | "fread" | "fwrite"),
                "{} is an extension but not marked as one",
                spec.name
            );
        }
    }
}

#[test]
fn arity_is_within_register_budget() {
    for spec in SYSCALLS {
        assert!(spec.argc <= 4, "{} declares {} args", spec.name, spec.argc);
    }
}

#[test]
fn core_calls_are_documented_in_the_table() {
    for num in [SYS_READ, SYS_WRITE, SYS_GETPID, SYS_EXIT, SYS_WAITPID, SYS_SPAWN, SYS_KILL] {
        assert!(
            SYSCALLS.iter().any(|s| s.num == num && s.implemented),
            "core syscall {} is missing from the table",
            num
        );
    }
}

#[test]
fn reserved_matches_unimplemented() {
    for spec in SYSCALLS {
        assert_eq!(
            spec.reserved, !spec.implemented,
            "{}: reserved must mirror implemented",
            spec.name
        );
    }
}

#[test]
fn abi_version_is_declared() {
    assert!(ABI_VERSION >= 1);
}
