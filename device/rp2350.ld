/* Raspberry Pi Pico 2 / Pico 2 W (RP2350A, 4 MB flash) link script for the
 * p2w native backend. The layout is shared with every RP2350 board
 * (rp2350_sections.ld); only the memory map is the board's own. */

MEMORY
{
    FLASH (rx)  : ORIGIN = 0x10000000, LENGTH = 4M
    RAM   (rwx) : ORIGIN = 0x20000000, LENGTH = 520K
}

INCLUDE rp2350_sections.ld
