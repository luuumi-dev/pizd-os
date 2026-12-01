ENTRY(_start)

SECTIONS
{
    . = 1M;

    .multiboot ALIGN(4K) : {
        KEEP(*(.multiboot))
    }

    .boot ALIGN(4K) : {
        *(.boot.text)
        *(.boot.rodata)
        *(.boot.data)
        *(.boot.bss)
    }

    .text ALIGN(4K) : {
        *(.text .text.*)
    }

    .rodata ALIGN(4K) : {
        *(.rodata .rodata.*)
    }

    .data ALIGN(4K) : {
        *(.data .data.*)
    }

    .bss ALIGN(4K) : {
        *(COMMON)
        *(.bss .bss.*)
    }

    _kernel_end = .;
}
