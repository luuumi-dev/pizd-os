//! uforkctx — проверяет, что fork сохраняет полный пользовательский контекст:
//! регистры, которые не входят в callee-saved набор, и состояние SSE.
//!
//! Проверка целиком написана на ассемблере: Rust-код между `int 0x80` и сверкой
//! сам пользовался бы регистрами, и тест перестал бы что-либо доказывать.

#![no_std]
#![no_main]

mod usys;

use core::panic::PanicInfo;
use usys::*;

static mut FORK_RESULT: u64 = 0;
static mut CTX_ERRORS: u64 = 0;

const R: [u64; 8] = [
    0x1111_1111_1111_1111,
    0x2222_2222_2222_2222,
    0x3333_3333_3333_3333,
    0x4444_4444_4444_4444,
    0x5555_5555_5555_5555,
    0x6666_6666_6666_6666,
    0x7777_7777_7777_7777,
    0x8888_8888_8888_8888,
];
const XMM: u64 = 0x0000_AAAA_AAAA_AAAA;

fn report(errors: u64, who: &str) {
    print(who);
    if errors == 0 {
        print(": context ok\n");
    } else {
        print(": CONTEXT MISMATCH mask=");
        print_i64(errors as i64);
        print("\n");
    }
}

#[no_mangle]
pub extern "C" fn _start(_argc: u64, _argv: *const *const u8) -> ! {
    let result_ptr = &raw mut FORK_RESULT as u64;
    let errors_ptr = &raw mut CTX_ERRORS as u64;

    unsafe {
        core::arch::asm!(
            // Указатели и счётчик ошибок — в регистрах, которые не проверяются.
            "mov r14, {rp}",
            "mov r15, {ep}",
            // Контрольные значения в регистрах, которые не обязаны переживать
            // обычный вызов, но обязаны переживать наш системный вызов.
            "mov rcx, {r0}",
            "mov rdx, {r1}",
            "mov rsi, {r2}",
            "mov rdi, {r3}",
            "mov r8,  {r4}",
            "mov r9,  {r5}",
            "mov r10, {r6}",
            "mov r11, {r7}",
            // Состояние SSE.
            "mov rax, {xmm}",
            "movq xmm7, rax",
            // fork
            "mov rax, {num}",
            "int 0x80",
            "mov [r14], rax",
            // Сверка регистров; маска ошибок копится в r12.
            "xor r12, r12",
            "mov rax, {r0}", "cmp rcx, rax", "je 21f", "or r12, 1",  "21:",
            "mov rax, {r1}", "cmp rdx, rax", "je 22f", "or r12, 2",  "22:",
            "mov rax, {r2}", "cmp rsi, rax", "je 23f", "or r12, 4",  "23:",
            "mov rax, {r3}", "cmp rdi, rax", "je 24f", "or r12, 8",  "24:",
            "mov rax, {r4}", "cmp r8, rax",  "je 25f", "or r12, 16", "25:",
            "mov rax, {r5}", "cmp r9, rax",  "je 26f", "or r12, 32", "26:",
            "mov rax, {r6}", "cmp r10, rax", "je 27f", "or r12, 64", "27:",
            "mov rax, {r7}", "cmp r11, rax", "je 28f", "or r12, 128", "28:",
            "movq rax, xmm7",
            "mov r13, {xmm}",
            "cmp rax, r13", "je 29f", "or r12, 256", "29:",
            "mov [r15], r12",
            rp = in(reg) result_ptr,
            ep = in(reg) errors_ptr,
            r0 = const R[0], r1 = const R[1], r2 = const R[2], r3 = const R[3],
            r4 = const R[4], r5 = const R[5], r6 = const R[6], r7 = const R[7],
            xmm = const XMM,
            num = const SYS_FORK,
            out("rax") _, out("rcx") _, out("rdx") _, out("rsi") _, out("rdi") _,
            out("r8") _, out("r9") _, out("r10") _, out("r11") _,
            out("r12") _, out("r13") _, out("r14") _, out("r15") _,
            out("xmm7") _,
        );
    }

    let pid = unsafe { core::ptr::read_volatile(&raw const FORK_RESULT) };
    let errors = unsafe { core::ptr::read_volatile(&raw const CTX_ERRORS) };

    if pid == 0 {
        report(errors, "child");
        exit(if errors == 0 { 7 } else { 2 });
    }

    report(errors, "parent");
    let code = waitpid(pid);
    print("parent: child status=");
    print_i64(code);
    print("\n");
    let ok = errors == 0 && code == 7;
    exit(if ok { 0 } else { 3 });
}

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    exit(-1);
}
