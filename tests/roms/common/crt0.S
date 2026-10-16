/* Mango test programs: the entry point. MIT, (c) 2026 Ethan Aldrich.
 * Sets the stack, clears the BSS and calls main(); main's return parks the CPU.
 * Registers by number (r1 = stack pointer, PowerPC SysV ABI). */

    .section .text.start, "ax"
    .globl _start
_start:
    lis     1, _stack_top@ha
    addi    1, 1, _stack_top@l
    li      0, 0
    stwu    0, -16(1)           /* a zero back chain ends the stack */

    lis     3, __bss_start@ha
    addi    3, 3, __bss_start@l
    lis     4, __bss_end@ha
    addi    4, 4, __bss_end@l
    subf    4, 3, 4
    srwi.   4, 4, 2
    beq     2f
    mtctr   4
1:  stw     0, 0(3)
    addi    3, 3, 4
    bdnz    1b
2:
    bl      main
3:  b       3b

    .section .note.GNU-stack, "", @progbits
