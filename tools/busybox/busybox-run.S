// Test launcher: replace /system/start with `/apps/busybox sh -c "..."`.
// Linux AArch64 syscalls: execve = 221, exit = 93.
    .section .text
    .global _start
_start:
    adr x0, path
    adr x1, argv
    adr x2, envp
    mov x8, #221
    svc #0
    mov x0, #127
    mov x8, #93
    svc #0

    .section .rodata
path:
    .asciz "/apps/busybox"
arg0:
    .asciz "sh"
arg1:
    .asciz "-c"
arg2:
    .asciz "/apps/busybox echo BUSYBOX_ALIVE; /apps/busybox echo BUSYBOX_APPLET; /apps/busybox cat /etc/motd; exit 0"
    .balign 8
argv:
    .quad arg0, arg1, arg2, 0
env_path:
    .asciz "PATH=/apps"
    .balign 8
envp:
    .quad env_path, 0
