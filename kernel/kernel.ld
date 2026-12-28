/* The kernel runs in the upper half and is loaded at physical 2 MiB, where current
   Raspberry Pi firmware puts 64 bit kernels. */
ENTRY(_start)
KERNEL_BASE = 0xFFFFFF8000000000;
PHDRS
{
  text PT_LOAD FLAGS(5);
  rodata PT_LOAD FLAGS(4);
  data PT_LOAD FLAGS(6);
}
SECTIONS
{
  . = KERNEL_BASE + 0x200000;
  __kernel_start = .;
  .text : AT(ADDR(.text) - KERNEL_BASE) { KEEP(*(.text.boot)) *(.text.vectors) *(.text .text.*) } :text
  . = ALIGN(4096);
  __text_end = .;
  .rodata : AT(ADDR(.rodata) - KERNEL_BASE) { *(.rodata .rodata.*) *(.eh_frame_hdr) *(.eh_frame .eh_frame.*) } :rodata
  . = ALIGN(4096);
  __rodata_end = .;
  .data : AT(ADDR(.data) - KERNEL_BASE) { *(.data .data.*) *(.got .got.*) . = ALIGN(4096); } :data
  __file_end = .;
  .bss (NOLOAD) : AT(ADDR(.bss) - KERNEL_BASE) { . = ALIGN(4096); __bss_start = .; *(.bss.pages) *(.bss .bss.*) *(COMMON) . = ALIGN(4096); __bss_end = .; } :data
  __kernel_end = .;
  __file_size = __file_end - __kernel_start;
  __image_size = __kernel_end - __kernel_start;
  /DISCARD/ : { *(.comment) *(.note .note.*) *(.ARM.attributes) }
}
