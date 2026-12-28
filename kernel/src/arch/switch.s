.section .text, "ax"

// fn cpu_switch(prev: *mut Context, next: *const Context)
.balign 64
.global cpu_switch
cpu_switch:
    mov     x9, sp
    stp     x19, x20, [x0]
    stp     x21, x22, [x0, #16]
    stp     x23, x24, [x0, #32]
    stp     x25, x26, [x0, #48]
    stp     x27, x28, [x0, #64]
    stp     x29, x30, [x0, #80]
    str     x9, [x0, #96]
    ldp     x19, x20, [x1]
    ldp     x21, x22, [x1, #16]
    ldp     x23, x24, [x1, #32]
    ldp     x25, x26, [x1, #48]
    ldp     x27, x28, [x1, #64]
    ldp     x29, x30, [x1, #80]
    ldr     x9, [x1, #96]
    mov     sp, x9
    ret

// First return address of every new thread.
.global thread_start
thread_start:
    mov     x29, xzr
    bl      thread_main
    brk     #1

// void *memcpy(void *dst, const void *src, size_t n), general registers only
.balign 64
.global memcpy
.global memmove
memmove:
    sub     x9, x0, x1
    cmp     x9, x2
    b.lo    copy_down
memcpy:
    mov     x3, x0
    cmp     x2, #64
    b.lo    2f
    // Aligned stores, the source may be unaligned (normal memory only).
    neg     x4, x3
    ands    x4, x4, #15
    b.eq    1f
    sub     x2, x2, x4
5:  ldrb    w5, [x1], #1
    strb    w5, [x3], #1
    subs    x4, x4, #1
    b.ne    5b
1:  subs    x2, x2, #64
    b.lo    3f
4:  ldp     x5, x6, [x1]
    ldp     x7, x8, [x1, #16]
    ldp     x9, x10, [x1, #32]
    ldp     x11, x12, [x1, #48]
    add     x1, x1, #64
    stp     x5, x6, [x3]
    stp     x7, x8, [x3, #16]
    stp     x9, x10, [x3, #32]
    stp     x11, x12, [x3, #48]
    add     x3, x3, #64
    subs    x2, x2, #64
    b.hs    4b
3:  add     x2, x2, #64
2:  cmp     x2, #8
    b.lo    6f
7:  ldr     x5, [x1], #8
    str     x5, [x3], #8
    sub     x2, x2, #8
    cmp     x2, #8
    b.hs    7b
6:  cbz     x2, 9f
8:  ldrb    w5, [x1], #1
    strb    w5, [x3], #1
    subs    x2, x2, #1
    b.ne    8b
9:  ret

// Overlapping move towards higher addresses, from the end.
copy_down:
    add     x3, x0, x2
    add     x1, x1, x2
    cmp     x2, #16
    b.lo    2f
1:  ldp     x5, x6, [x1, #-16]!
    stp     x5, x6, [x3, #-16]!
    sub     x2, x2, #16
    cmp     x2, #16
    b.hs    1b
2:  cbz     x2, 4f
3:  ldrb    w5, [x1, #-1]!
    strb    w5, [x3, #-1]!
    subs    x2, x2, #1
    b.ne    3b
4:  ret

// void *memset(void *dst, int c, size_t n)
.balign 64
.global memset
memset:
    mov     x3, x0
    and     x1, x1, #0xff
    orr     x1, x1, x1, lsl #8
    orr     x1, x1, x1, lsl #16
    orr     x1, x1, x1, lsl #32
    cmp     x2, #64
    b.lo    2f
    neg     x4, x3
    ands    x4, x4, #15
    b.eq    1f
    sub     x2, x2, x4
5:  strb    w1, [x3], #1
    subs    x4, x4, #1
    b.ne    5b
1:  subs    x2, x2, #64
    b.lo    3f
4:  stp     x1, x1, [x3]
    stp     x1, x1, [x3, #16]
    stp     x1, x1, [x3, #32]
    stp     x1, x1, [x3, #48]
    add     x3, x3, #64
    subs    x2, x2, #64
    b.hs    4b
3:  add     x2, x2, #64
2:  cbz     x2, 7f
6:  strb    w1, [x3], #1
    subs    x2, x2, #1
    b.ne    6b
7:  ret
