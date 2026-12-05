/* Seeed Studio XIAO RP2350 link script for the p2w native backend.
 *
 * The same chip as the Pico 2 (RP2350A) with the same 12 MHz crystal, and
 * its default serial console is UART0 on GPIO0/GPIO1 (pins D6/D7), exactly
 * what device/boot.c drives. So the only difference p2w sees is the flash:
 * 2 MB instead of 4 MB (Seeed's schematic v1.0; NuttX and Zephyr board
 * docs). The layout is shared (rp2350_sections.ld). */

MEMORY
{
    FLASH (rx)  : ORIGIN = 0x10000000, LENGTH = 2M
    RAM   (rwx) : ORIGIN = 0x20000000, LENGTH = 520K
}

INCLUDE rp2350_sections.ld
