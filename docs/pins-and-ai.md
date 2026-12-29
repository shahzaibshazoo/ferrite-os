# Pins, buses and AI

Wanted: the best system for work close to the hardware on a Raspberry Pi 4. Pins and buses as easy as files, and AI models that run on the board.
**Implemented on main (Tracks 41 to 44) and verified on host and QEMU `raspi4b`.** See `DESIGN.md` Sections 10 and 11 for the ABI contract. Physical board electrical measurements and Cortex-A72 GGUF speed benchmarks still require a real Raspberry Pi.

## Pins and buses

| Part | What is needed |
|---|---|
| Kernel | GPIO with levels, functions, pulls and edge interrupts. PWM in hardware. I2C, SPI, more serial ports. Later 1-Wire and exact waveforms through DMA. A realtime class for programs with a limit on their time, today only threads of the kernel can have it |
| Interface | One device per controller (`/dev/gpio`, `/dev/i2c1`, `/dev/spi0`, `/dev/pwm0`, `/dev/ttyS1`), a group `gpio` for the rights, one owner per pin at a time |
| Library | A crate for programs with pins by number of the header and by GPIO number, waits for edges, transfers on the buses |
| Commands | `gpio`, `i2c`, `spi`, `pwm` |
| Desktop | An application that shows the 40 pin header live: function, level and owner of each pin, with switches |

There is a start: `crates/fe-bcm/src/gpio.rs` sets functions, pulls and levels of all 58 pins. It has no interrupts and no PWM.

**Offer only GPIO 0 to 27, the pins of the header.** All others are wired on the board: Ethernet (28, 29, 46 to 57), Bluetooth and Wi-Fi (30 to 39), sound (40, 41),
the green light (42), the boot flash (43), camera and display (44, 45). In the emulator, switching 48 to 53 also moves the SD card to another controller.

Addresses as the processor sees them, from `third_party/firmware/bcm2711-rpi-4-b.dtb`:

| Block | Address |
|---|---|
| gpio | 0xFE200000 |
| uart 0, 2, 3, 4, 5 | 0xFE201000, 0xFE201400, 0xFE201600, 0xFE201800, 0xFE201A00 |
| uart 1 | 0xFE215040 |
| i2c 0, 1 | 0xFE205000, 0xFE804000 |
| i2c 3, 4, 5, 6 | 0xFE205600, 0xFE205800, 0xFE205A00, 0xFE205C00 |
| spi 0, 3, 4, 5, 6 | 0xFE204000, 0xFE204600, 0xFE204800, 0xFE204A00, 0xFE204C00 |
| spi 1, 2 | 0xFE215080, 0xFE2150C0 |
| pwm | 0xFE20C000 |
| i2s | 0xFE203000 |

Register descriptions: https://datasheets.raspberrypi.com/bcm2711/bcm2711-peripherals.pdf

## AI models

The processor has four Cortex-A72 cores with NEON. It has no instructions for dot products and no half precision arithmetic. Using the graphics unit
would need a driver and a shader compiler of our own, so everything runs on the cores, and memory speed will be the limit for language models.

| Part | What is needed |
|---|---|
| Engine | A pure Rust crate: tensors, quantised matrix products with NEON, a thread per core |
| Language models | GGUF files, tokenizer, sampling, chat templates. Start with models below 1 GB |
| Pictures | A small network for classification, later detection |
| Service | `aid`, one process that holds the model, with a local socket and an HTTP interface for the network |
| Programs | `ai` for the command line, an assistant on the desktop |

Format: https://github.com/ggml-org/ggml/blob/master/docs/gguf.md

What the kernel may need: large pages for the weights, files mapped into memory, threads bound to a core. Measure before building any of it.
Honest speed numbers can only come from the real board.

## Other ideas

A runtime for WebAssembly programs (`wasmi`), scheduled jobs, sound, a scripting language for pins. Wi-Fi and Bluetooth need closed firmware on their chip, so they do not fit rule 2 of the design.
