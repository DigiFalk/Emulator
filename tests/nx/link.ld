ENTRY(_start)
SECTIONS {
  . = 0;
  .text : { *(.start) *(.text*) . = ALIGN(4096); } __text_end = .;
  __ro_start = .;
  .rodata : { *(.rodata*) . = ALIGN(4096); } __ro_size = . - __ro_start;
  __data_start = .;
  .data : { *(.data*) *(.got*) QUAD(0) . = ALIGN(4096); } __data_size = . - __data_start;
  __file_end = .;
  .bss (NOLOAD) : { *(.bss*) *(COMMON) . = ALIGN(16); } __bss_size = . - __file_end;
  /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}
