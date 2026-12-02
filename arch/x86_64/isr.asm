BITS 64

extern rust_trap_handler

%macro ISR_NOERR 1
global isr%1
isr%1:
    push qword 0        ; dummy error code
    push qword %1       ; vector
    jmp isr_common
%endmacro

%macro ISR_ERR 1
global isr%1
isr%1:
    push qword %1       ; vector (error code already pushed by CPU)
    jmp isr_common
%endmacro

; CPU Exceptions 0..31
ISR_NOERR 0
ISR_NOERR 1
ISR_NOERR 2
ISR_NOERR 3
ISR_NOERR 4
ISR_NOERR 5
ISR_NOERR 6
ISR_NOERR 7
ISR_ERR   8
ISR_NOERR 9
ISR_ERR   10
ISR_ERR   11
ISR_ERR   12
ISR_ERR   13
ISR_ERR   14
ISR_NOERR 15
ISR_NOERR 16
ISR_ERR   17
ISR_NOERR 18
ISR_NOERR 19
ISR_NOERR 20
ISR_ERR   21

; Hardware IRQs (remapped to 32..47)
ISR_NOERR 32    ; PIT timer (IRQ0)
ISR_NOERR 33    ; PS/2 keyboard (IRQ1)
ISR_NOERR 44    ; PS/2 mouse (IRQ12)

; Syscall vector 0x80 (128)
ISR_NOERR 128

isr_common:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15

    mov rdi, rsp
    mov rbx, rsp        ; preserve the trap frame across the aligned Rust call
    and rsp, -16
    sub rsp, 512
    fxsave64 [rsp]      ; Rust and scheduled tasks may use x87/SSE
    cld                 ; user code may have set DF; the Rust ABI requires DF=0
    call rust_trap_handler
    fxrstor64 [rsp]
    mov rsp, rbx

    pop r15
    pop r14
    pop r13
    pop r12
    pop r11
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax

    add rsp, 16         ; pop vector + error code
    iretq

; void switch_to(uint64_t *old_rsp, uint64_t new_rsp)
global switch_to
switch_to:
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15

    mov [rdi], rsp
    mov rsp, rsi

    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

; Возврат в user mode для процесса, созданного fork.
; На стеке: FP-состояние (512 байт), затем rdi,rsi,rdx,rcx,r8..r11, затем кадр iretq.
; rax=0 — значение, которое увидит ребёнок.
global fork_return
fork_return:
    fxrstor64 [rsp]
    add rsp, 512
    add rsp, 8          ; выравнивающее слово перед регистрами
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop r8
    pop r9
    pop r10
    pop r11
    xor eax, eax
    iretq

global load_idt_asm
load_idt_asm:
    lidt [rdi]
    ret

; void load_gdt_and_tss(const Gdtr *gdtr, uint16_t tss_sel)
global load_gdt_and_tss
load_gdt_and_tss:
    lgdt [rdi]
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax
    ; Far return to reload CS = 0x08
    pop rax
    push qword 0x08
    push rax
    ltr si
    retfq

; void enter_ring3(uint64_t entry_rip, uint64_t user_rsp, uint64_t argc, uint64_t argv)
; На входе: rdi=entry, rsi=rsp, rdx=argc, rcx=argv
global enter_ring3
enter_ring3:
    cli
    fxrstor64 [rel initial_fx_state]
    mov ax, 0x1B        ; USER_DS (0x18 | 3)
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    push qword 0x1B     ; SS
    push rsi            ; RSP
    push qword 0x202    ; RFLAGS (IF=1)
    push qword 0x23     ; CS = USER_CS (0x20 | 3)
    push rdi            ; RIP
    mov rdi, rdx        ; argc — первый аргумент по SysV
    mov rsi, rcx        ; argv — второй аргумент
    iretq

section .rodata
align 16
initial_fx_state:
    dw 0x037F          ; x87 control word
    times 22 db 0
    dd 0x1F80          ; default MXCSR
    dd 0
    times 480 db 0
