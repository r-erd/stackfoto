#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define FF680W_VID 0x04b8
#define FF680W_PID 0x016b
#define DEFAULT_GAP_US 2000L
#define MAX_GAP_US 10000000L
#define MAX_HANDLES 32
#define ENDPOINT_IN 0x80
#define LIBUSB_ERROR_NOT_FOUND (-5)

typedef void libusb_device;
typedef void libusb_device_handle;

struct libusb_device_descriptor {
    uint8_t bLength;
    uint8_t bDescriptorType;
    uint16_t bcdUSB;
    uint8_t bDeviceClass;
    uint8_t bDeviceSubClass;
    uint8_t bDeviceProtocol;
    uint8_t bMaxPacketSize0;
    uint16_t idVendor;
    uint16_t idProduct;
    uint16_t bcdDevice;
    uint8_t iManufacturer;
    uint8_t iProduct;
    uint8_t iSerialNumber;
    uint8_t bNumConfigurations;
};
_Static_assert(sizeof(struct libusb_device_descriptor) == 18, "libusb descriptor layout");

extern int libusb_bulk_transfer(libusb_device_handle *, unsigned char, unsigned char *, int, int *, unsigned int);
extern void libusb_close(libusb_device_handle *);
extern libusb_device *libusb_get_device(libusb_device_handle *);
extern int libusb_get_device_descriptor(libusb_device *, struct libusb_device_descriptor *);

static long gap_us = DEFAULT_GAP_US;
static pthread_once_t init_once = PTHREAD_ONCE_INIT;
static pthread_mutex_t table_lock = PTHREAD_MUTEX_INITIALIZER;

struct slot {
    libusb_device_handle *handle;
    int apply_gap;
    int have_in;
    struct timespec last_in;
};
static struct slot table[MAX_HANDLES];

static long env_gap_us(void) {
    const char *text = getenv("FF680W_USB_GAP_US");
    if (!text) return DEFAULT_GAP_US;
    char *end;
    long value = strtol(text, &end, 10);
    if (end == text || *end != '\0' || errno == ERANGE || value < 0 || value > MAX_GAP_US) {
        return DEFAULT_GAP_US;
    }
    return value;
}

static void init(void) {
    errno = 0;
    gap_us = env_gap_us();
}

static int identify(libusb_device_handle *h) {
    struct libusb_device_descriptor desc;
    libusb_device *dev = libusb_get_device(h);
    if (!dev || libusb_get_device_descriptor(dev, &desc) != 0) return -1;
    return desc.idVendor == FF680W_VID && desc.idProduct == FF680W_PID ? 1 : 0;
}

static int older_in(const struct slot *a, const struct slot *b) {
    if (a->last_in.tv_sec != b->last_in.tv_sec) return a->last_in.tv_sec < b->last_in.tv_sec;
    return a->last_in.tv_nsec < b->last_in.tv_nsec;
}

static struct slot *slot_for(libusb_device_handle *h, int create) {
    struct slot *free_slot = NULL;
    struct slot *oldest = &table[0];
    for (int i = 0; i < MAX_HANDLES; i++) {
        if (table[i].handle == h) return &table[i];
        if (!table[i].handle && !free_slot) free_slot = &table[i];
        if (older_in(&table[i], oldest)) oldest = &table[i];
    }
    if (!create) return NULL;
    struct slot *s = free_slot ? free_slot : oldest;
    memset(s, 0, sizeof *s);
    s->handle = h;
    s->apply_gap = identify(h) != 0;
    return s;
}

static struct timespec add_us(struct timespec t, long us) {
    t.tv_sec += us / 1000000L;
    t.tv_nsec += (us % 1000000L) * 1000L;
    if (t.tv_nsec >= 1000000000L) {
        t.tv_sec += 1;
        t.tv_nsec -= 1000000000L;
    }
    return t;
}

static void sleep_until(const struct timespec *deadline) {
    for (;;) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        long long remaining_ns = (long long)(deadline->tv_sec - now.tv_sec) * 1000000000LL
            + (long long)(deadline->tv_nsec - now.tv_nsec);
        if (remaining_ns <= 0) return;
        struct timespec req = { (time_t)(remaining_ns / 1000000000LL), (long)(remaining_ns % 1000000000LL) };
        nanosleep(&req, NULL);
    }
}

static int ff680w_bulk_transfer(libusb_device_handle *h, unsigned char ep, unsigned char *data,
                                int len, int *transferred, unsigned int timeout_ms) {
    int is_in = (ep & ENDPOINT_IN) != 0;
    struct timespec deadline = {0, 0};
    int must_wait = 0;

    pthread_once(&init_once, init);

    if (!is_in && gap_us > 0) {
        pthread_mutex_lock(&table_lock);
        struct slot *s = slot_for(h, 0);
        if (s && s->apply_gap && s->have_in) {
            deadline = add_us(s->last_in, gap_us);
            must_wait = 1;
        }
        pthread_mutex_unlock(&table_lock);
    }
    if (must_wait) sleep_until(&deadline);

    int rc = libusb_bulk_transfer(h, ep, data, len, transferred, timeout_ms);

    if (is_in) {
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        pthread_mutex_lock(&table_lock);
        struct slot *s = slot_for(h, 1);
        s->last_in = now;
        s->have_in = 1;
        pthread_mutex_unlock(&table_lock);
    }
    return rc;
}

static void ff680w_close(libusb_device_handle *h) {
    pthread_once(&init_once, init);
    pthread_mutex_lock(&table_lock);
    struct slot *s = slot_for(h, 0);
    if (s) memset(s, 0, sizeof *s);
    pthread_mutex_unlock(&table_lock);
    libusb_close(h);
}

__attribute__((used)) static struct {
    const void *replacement;
    const void *replacee;
} _interpose_bulk __attribute__((section("__DATA,__interpose"))) = {
    (const void *)&ff680w_bulk_transfer,
    (const void *)&libusb_bulk_transfer,
};

__attribute__((used)) static struct {
    const void *replacement;
    const void *replacee;
} _interpose_close __attribute__((section("__DATA,__interpose"))) = {
    (const void *)&ff680w_close,
    (const void *)&libusb_close,
};
