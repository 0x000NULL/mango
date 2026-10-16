/* Mango test programs: the DOL layout. MIT, (c) 2026 Ethan Aldrich.
 * Code from 80003100h, the usual start of a program (YAGCD 4.2.4.1); a 64 KB stack above the BSS. */

ENTRY(_start)

PHDRS
{
    text PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
}

SECTIONS
{
    . = 0x80003100;
    .text : {
        *(.text.start)
        *(.text .text.*)
    } :text
    . = ALIGN(32);
    .rodata : {
        *(.rodata .rodata.*)
        *(.sdata2 .sdata2.* .sbss2 .sbss2.*)
    } :text
    . = ALIGN(32);
    .data : {
        *(.data .data.*)
        *(.sdata .sdata.*)
    } :data
    . = ALIGN(32);
    .bss : {
        __bss_start = .;
        *(.sbss .sbss.*)
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(32);
        __bss_end = .;
    } :data
    _stack_top = __bss_end + 0x10000;

    /DISCARD/ : {
        *(.comment) *(.note .note.*) *(.eh_frame .eh_frame_hdr) *(.gnu.attributes) *(.got2) *(.fixup)
    }
}
