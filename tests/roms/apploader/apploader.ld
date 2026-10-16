/* Mango's apploader: linked where it runs, 81200000h (YAGCD 13.3). MIT, (c) 2026 Ethan Aldrich. */

ENTRY(apploader_entry)

PHDRS
{
    text PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}

SECTIONS
{
    . = 0x81200000;
    .text : { *(.text .text.*) } :text
    . = ALIGN(32);
    .rodata : { *(.rodata .rodata.*) *(.sdata2 .sdata2.* .sbss2 .sbss2.*) } :text
    . = ALIGN(32);
    .data : { *(.data .data.*) *(.sdata .sdata.*) } :data
    . = ALIGN(32);
    .bss : { *(.sbss .sbss.*) *(.bss .bss.*) *(COMMON) . = ALIGN(32); } :data

    /DISCARD/ : {
        *(.comment) *(.note .note.*) *(.eh_frame .eh_frame_hdr) *(.gnu.attributes) *(.got2) *(.fixup)
    }
}
