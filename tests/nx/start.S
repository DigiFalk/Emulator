// NRO-kop voor onze kern (NX) of een gewone Linux-start voor qemu.
        .section .start, "ax"
        .globl _start
_start:
#ifdef NX
        b 1f
        .word 0, 0, 0
        .ascii "NRO0"
        .word 0, __file_end, 0
        .word 0, __text_end, __ro_start, __ro_size, __data_start, __data_size, __bss_size, 0
        .space 0x40
1:
#endif
        bl main
#ifdef NX
        svc #0x07
#else
        mov x0, #0
        mov x8, #93
        svc #0
#endif
// void emit(const void *data, unsigned long len)
        .globl emit
emit:
#ifdef NX
        svc #0x27
#else
        mov x2, x1
        mov x1, x0
        mov x0, #1
        mov x8, #64
        svc #0
#endif
        ret
