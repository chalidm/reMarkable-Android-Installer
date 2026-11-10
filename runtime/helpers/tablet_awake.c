// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Chalid Raqami
//
// Minimal, libc-free aarch64 helper used by the desktop installer while it is
// connected to a supported reMarkable tablet. Stock Xochitl maintains a display-idle
// timer independently of systemd and the kernel suspend blockers. A KEY_WAKEUP
// event is the narrow Linux input event for resetting that timer without
// synthesising a touch, pen stroke, or power-button action.

typedef unsigned short u16;
typedef unsigned int u32;
typedef long s64;
typedef unsigned long u64;

enum {
    sys_ioctl = 29,
    sys_openat = 56,
    sys_close = 57,
    sys_read = 63,
    sys_write = 64,
    sys_ppoll = 73,
    sys_exit = 93,
    sys_nanosleep = 101,
};

enum {
    at_fdcwd = -100,
    o_wronly = 1,
    o_nonblock = 04000,
    ev_syn = 0,
    ev_key = 1,
    syn_report = 0,
    key_wakeup = 143,
    bus_usb = 3,
    ui_set_evbit = 0x40045564,
    ui_set_keybit = 0x40045565,
    ui_dev_setup = 0x405c5503,
    ui_dev_create = 0x5501,
    ui_dev_destroy = 0x5502,
    poll_in = 0x0001,
    poll_error = 0x0008,
    poll_hangup = 0x0010,
    poll_invalid = 0x0020,
};

#ifndef RM_INSTALLER_AWAKE_TIMEOUT_SECONDS
#define RM_INSTALLER_AWAKE_TIMEOUT_SECONDS 600
#endif

struct input_id {
    u16 bustype;
    u16 vendor;
    u16 product;
    u16 version;
};

struct uinput_setup {
    struct input_id id;
    char name[80];
    u32 ff_effects_max;
};

struct input_event {
    s64 seconds;
    s64 microseconds;
    u16 type;
    u16 code;
    int value;
};

struct timespec {
    s64 seconds;
    s64 nanoseconds;
};

struct pollfd {
    int descriptor;
    short events;
    short returned_events;
};

static long call5(long number, long arg0, long arg1, long arg2, long arg3,
                  long arg4) {
    register long x0 __asm__("x0") = arg0;
    register long x1 __asm__("x1") = arg1;
    register long x2 __asm__("x2") = arg2;
    register long x3 __asm__("x3") = arg3;
    register long x4 __asm__("x4") = arg4;
    register long x8 __asm__("x8") = number;
    __asm__ volatile("svc 0"
                     : "+r"(x0)
                     : "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x8)
                     : "memory", "cc");
    return x0;
}

static long call4(long number, long arg0, long arg1, long arg2, long arg3) {
    register long x0 __asm__("x0") = arg0;
    register long x1 __asm__("x1") = arg1;
    register long x2 __asm__("x2") = arg2;
    register long x3 __asm__("x3") = arg3;
    register long x8 __asm__("x8") = number;
    __asm__ volatile("svc 0"
                     : "+r"(x0)
                     : "r"(x1), "r"(x2), "r"(x3), "r"(x8)
                     : "memory", "cc");
    return x0;
}

static long call3(long number, long arg0, long arg1, long arg2) {
    return call4(number, arg0, arg1, arg2, 0);
}

static long text_length(const char *text) {
    long length = 0;
    while (text[length] != '\0') {
        ++length;
    }
    return length;
}

static int write_all(int descriptor, const void *buffer, long length) {
    const char *cursor = (const char *)buffer;
    while (length > 0) {
        long written = call3(sys_write, descriptor, (long)cursor, length);
        if (written <= 0) {
            return -1;
        }
        cursor += written;
        length -= written;
    }
    return 0;
}

static void write_text(int descriptor, const char *text) {
    (void)write_all(descriptor, text, text_length(text));
}

static void terminate(int status) {
    (void)call3(sys_exit, status, 0, 0);
    for (;;) {
    }
}

static int emit_event(int descriptor, u16 type, u16 code, int value) {
    struct input_event event;
    event.seconds = 0;
    event.microseconds = 0;
    event.type = type;
    event.code = code;
    event.value = value;
    return write_all(descriptor, &event, sizeof(event));
}

static int emit_wakeup(int descriptor) {
    if (emit_event(descriptor, ev_key, key_wakeup, 1) != 0 ||
        emit_event(descriptor, ev_syn, syn_report, 0) != 0 ||
        emit_event(descriptor, ev_key, key_wakeup, 0) != 0 ||
        emit_event(descriptor, ev_syn, syn_report, 0) != 0) {
        return -1;
    }
    return 0;
}

void _start(void) {
    static const char device_path[] = "/dev/uinput";
    static const char device_name[] = "reMarkable installer wakeup";
    static const char ready[] = "RMINSTALLER_AWAKE\n";
    static const char acknowledged[] = "RMINSTALLER_AWAKE_PULSE\n";
    static const char unavailable[] = "RMINSTALLER_ACTIVITY_UNAVAILABLE\n";
    static const char timed_out[] = "RMINSTALLER_AWAKE_TIMEOUT\n";
    struct uinput_setup setup;
    struct timespec settle = {0, 250000000};
    struct pollfd heartbeat;
    char input[64];
    long descriptor;
    unsigned long index;

    for (index = 0; index < sizeof(setup); ++index) {
        ((char *)&setup)[index] = 0;
    }
    setup.id.bustype = bus_usb;
    setup.id.vendor = 0x2d1f;
    setup.id.product = 0x0001;
    setup.id.version = 1;
    for (index = 0; device_name[index] != '\0' && index + 1 < sizeof(setup.name); ++index) {
        setup.name[index] = device_name[index];
    }

    descriptor = call4(sys_openat, at_fdcwd, (long)device_path,
                       o_wronly | o_nonblock, 0);
    if (descriptor < 0 ||
        call3(sys_ioctl, descriptor, ui_set_evbit, ev_key) < 0 ||
        call3(sys_ioctl, descriptor, ui_set_keybit, key_wakeup) < 0 ||
        call3(sys_ioctl, descriptor, ui_dev_setup, (long)&setup) < 0 ||
        call3(sys_ioctl, descriptor, ui_dev_create, 0) < 0) {
        write_text(2, unavailable);
        if (descriptor >= 0) {
            (void)call3(sys_close, descriptor, 0, 0);
        }
        terminate(1);
    }

    // Give udev and Xochitl time to subscribe before the first activity event.
    (void)call3(sys_nanosleep, (long)&settle, 0, 0);
    if (emit_wakeup((int)descriptor) != 0) {
        write_text(2, unavailable);
        (void)call3(sys_ioctl, descriptor, ui_dev_destroy, 0);
        (void)call3(sys_close, descriptor, 0, 0);
        terminate(1);
    }
    write_text(1, ready);

    heartbeat.descriptor = 0;
    heartbeat.events = poll_in;
    for (;;) {
        // A lost desktop process can leave the USB TCP session half-open for
        // hours, so EOF is not a sufficient lifetime boundary for the kernel
        // wake lock held by the parent shell. Require a fresh installer pulse
        // at least once every ten minutes. Exiting returns control to that
        // shell, whose EXIT trap releases the wake lock, logind inhibitor,
        // runtime sleep-target masks, token and uinput device.
        struct timespec heartbeat_timeout = {
            RM_INSTALLER_AWAKE_TIMEOUT_SECONDS, 0
        };
        heartbeat.returned_events = 0;
        long readable = call5(sys_ppoll, (long)&heartbeat, 1,
                              (long)&heartbeat_timeout, 0, 0);
        if (readable == 0) {
            write_text(2, timed_out);
            break;
        }
        if (readable < 0 ||
            (heartbeat.returned_events &
             (poll_error | poll_hangup | poll_invalid)) != 0) {
            write_text(2, unavailable);
            break;
        }
        if ((heartbeat.returned_events & poll_in) == 0) {
            continue;
        }
        long received = call3(sys_read, 0, (long)input, sizeof(input));
        if (received == 0) {
            break;
        }
        if (received < 0) {
            write_text(2, unavailable);
            break;
        }
        if (emit_wakeup((int)descriptor) != 0) {
            write_text(2, unavailable);
            break;
        }
        write_text(1, acknowledged);
    }

    (void)call3(sys_ioctl, descriptor, ui_dev_destroy, 0);
    (void)call3(sys_close, descriptor, 0, 0);
    terminate(0);
}
