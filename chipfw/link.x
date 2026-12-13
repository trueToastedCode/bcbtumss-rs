/* BCM20702A1 patch RAM. Broadcom's own patch code lives at 0x938E0..0x9AB30, i.e.
 * this region is reserved for patches and survives Launch_RAM. The config TLVs
 * occupy 0x90000.. (ours are ~1.5 KB). */
MEMORY
{
  PATCH (rwx) : ORIGIN = 0x00093900, LENGTH = 0x7000
}

ENTRY(hci_lookup_hook)

/* only .text is loaded - no ELF/program headers in patch RAM */
PHDRS
{
  text PT_LOAD;
}

SECTIONS
{
  .text : ALIGN(4)
  {
    KEEP(*(.text.hci_lookup_hook))
    *(.text .text.*)
    *(.rodata .rodata.*)
    . = ALIGN(4);
    /* writable data is loaded as part of the image; .bss becomes explicit zeros */
    *(.data .data.*)
    *(.bss .bss.* COMMON)
    . = ALIGN(4);
  } > PATCH :text

  /* Hook table read by bcmfw (ROM address -> target), not loaded onto the chip. */
  .bcbtums.hooks 0 (INFO) : { KEEP(*(.bcbtums.hooks)) }
  /* Direct ROM word replacements (rom_addr, original, value), not loaded. */
  .bcbtums.words 0 (INFO) : { KEEP(*(.bcbtums.words)) }

  /DISCARD/ : { *(.ARM.exidx*) *(.ARM.extab*) *(.comment) }
}
