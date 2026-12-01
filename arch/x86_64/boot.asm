; Multiboot1 header + 32-bit -> 64-bit Long Mode transition (like Linux head_64.S)
BITS 32

MB_MAGIC    equ 0x1BADB002
MB_FLAGS    equ 0x00000003      ; align modules + memory map
MB_CHECKSUM equ -(MB_MAGIC + MB_FLAGS)

section .multiboot
align 4
    dd MB_MAGIC
    dd MB_FLAGS
    dd MB_CHECKSUM

section .boot.bss nobits alloc write
align 4096
pml4_table:     resb 4096
pdpt_table:     resb 4096
pd_table:       resb 4096
boot_stack_bot: resb 16384
boot_stack_top:

section .boot.data
align 4
mb_info_ptr: dd 0

align 8
gdt64:
    dq 0                        ; 0x00: null
.code: equ $ - gdt64
    dq (1<<43) | (1<<44) | (1<<47) | (1<<53) ; 0x08: 64-bit code
.data: equ $ - gdt64
    dq (1<<44) | (1<<47) | (1<<41)           ; 0x10: 64-bit data
.pointer:
    dw $ - gdt64 - 1
    dq gdt64

section .boot.text
global _start
extern start_kernel

_start:
    cli
    cld
    mov [mb_info_ptr], ebx
    mov esp, boot_stack_top

    ; Zero page tables
    mov edi, pml4_table
    xor eax, eax
    mov ecx, 3072               ; 3 * 4096 / 4 dwords
    rep stosd

    ; Identity map first 1 GiB using 2 MiB huge pages (512 * 2MiB)
    ; PML4[0] -> PDPT
    mov eax, pdpt_table
    or eax, 0b11                ; present + writable
    mov [pml4_table], eax

    ; PDPT[0] -> PD
    mov eax, pd_table
    or eax, 0b11
    mov [pdpt_table], eax

    ; PD[0..511] -> 2 MiB pages
    mov ecx, 0
.map_pd:
    mov eax, 0x200000
    mul ecx
    or eax, 0b10000011          ; present + writable + huge (PS)
    mov [pd_table + ecx * 8], eax
    inc ecx
    cmp ecx, 512
    jne .map_pd

    ; Load CR3
    mov eax, pml4_table
    mov cr3, eax

    ; Enable PAE (CR4.PAE = bit 5)
    mov eax, cr4
    or eax, 1 << 5
    mov cr4, eax

    ; Enable Long Mode in EFER MSR (0xC0000080, bit 8 = LME)
    mov ecx, 0xC0000080
    rdmsr
    or eax, 1 << 8
    wrmsr

    ; Enable Paging (CR0.PG = bit 31)
    mov eax, cr0
    or eax, 1 << 31
    mov cr0, eax

    ; Load 64-bit GDT and far jump to 64-bit code
    lgdt [gdt64.pointer]
    jmp gdt64.code:long_mode_start

BITS 64
long_mode_start:
    mov ax, gdt64.data
    mov ds, ax
    mov es, ax
    mov fs, ax
    mov gs, ax
    mov ss, ax

    ; Enable SSE (clear CR0.EM, set CR0.MP, set CR4.OSFXSR + CR4.OSXMMEXCPT)
    mov rax, cr0
    and ax, 0xFFFB              ; clear EM (bit 2)
    or ax, 0x2                  ; set MP (bit 1)
    mov cr0, rax
    mov rax, cr4
    or ax, (1 << 9) | (1 << 10) ; OSFXSR + OSXMMEXCPT
    mov cr4, rax

    ; Pass multiboot_info pointer (zero-extended) in RDI
    mov edi, [rel mb_info_ptr]
    and rsp, ~0xF
    call start_kernel

.halt:
    cli
    hlt
    jmp .halt
