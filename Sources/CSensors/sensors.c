// Hardware sensors for macOS: HID temperature sensors and the System Management Controller.
#include "CSensors.h"

#include <CoreFoundation/CoreFoundation.h>
#include <IOKit/IOKitLib.h>
#include <IOKit/hidsystem/IOHIDEventSystemClient.h>
#include <IOKit/hidsystem/IOHIDServiceClient.h>
#include <math.h>
#include <string.h>
#include <stdint.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <net/if.h>
#include <net/if_media.h>
#include <unistd.h>
#include <IOKit/IOCFPlugIn.h>
#include <IOKit/storage/nvme/NVMeSMARTLibExternal.h>

// ---------------------------------------------------------------------------
// IOHID event system (private but stable API used by powermetrics & co)
// ---------------------------------------------------------------------------

typedef IOHIDEventSystemClientRef MCHIDClientRef;
typedef IOHIDServiceClientRef MCHIDServiceRef;
typedef CFTypeRef MCHIDEventRef;

extern MCHIDClientRef IOHIDEventSystemClientCreate(CFAllocatorRef allocator);
extern int IOHIDEventSystemClientSetMatching(MCHIDClientRef client, CFDictionaryRef match);
extern MCHIDEventRef IOHIDServiceClientCopyEvent(MCHIDServiceRef service, int64_t type, int32_t options, int64_t timestamp);
extern double IOHIDEventGetFloatValue(MCHIDEventRef event, int32_t field);

#define MC_HID_EVENT_TYPE_TEMPERATURE 15
#define MC_HID_FIELD_TEMPERATURE (MC_HID_EVENT_TYPE_TEMPERATURE << 16)
#define MC_MAX_TEMPS 128

static MCHIDClientRef g_client = NULL;
static int g_temp_count = 0;
static char g_temp_names[MC_MAX_TEMPS][64];
static double g_temp_values[MC_MAX_TEMPS];

static void mc_hid_init(void) {
    if (g_client) return;
    g_client = IOHIDEventSystemClientCreate(kCFAllocatorDefault);
    if (!g_client) return;
    int page = 0xff00, usage = 5; // AppleVendor / TemperatureSensor
    CFNumberRef nPage = CFNumberCreate(NULL, kCFNumberIntType, &page);
    CFNumberRef nUsage = CFNumberCreate(NULL, kCFNumberIntType, &usage);
    const void *keys[] = {CFSTR("PrimaryUsagePage"), CFSTR("PrimaryUsage")};
    const void *vals[] = {nPage, nUsage};
    CFDictionaryRef match = CFDictionaryCreate(NULL, keys, vals, 2, &kCFTypeDictionaryKeyCallBacks,
                                               &kCFTypeDictionaryValueCallBacks);
    IOHIDEventSystemClientSetMatching(g_client, match);
    CFRelease(match);
    CFRelease(nPage);
    CFRelease(nUsage);
}

void mc_temps_refresh(void) {
    mc_hid_init();
    g_temp_count = 0;
    if (!g_client) return;
    CFArrayRef services = IOHIDEventSystemClientCopyServices(g_client);
    if (!services) return;
    CFIndex n = CFArrayGetCount(services);
    for (CFIndex i = 0; i < n && g_temp_count < MC_MAX_TEMPS; i++) {
        MCHIDServiceRef svc = (MCHIDServiceRef)CFArrayGetValueAtIndex(services, i);
        CFTypeRef nameRef = IOHIDServiceClientCopyProperty(svc, CFSTR("Product"));
        MCHIDEventRef ev = IOHIDServiceClientCopyEvent(svc, MC_HID_EVENT_TYPE_TEMPERATURE, 0, 0);
        if (ev) {
            double v = IOHIDEventGetFloatValue(ev, MC_HID_FIELD_TEMPERATURE);
            if (v > -50 && v < 200) {
                char *dst = g_temp_names[g_temp_count];
                dst[0] = 0;
                if (nameRef && CFGetTypeID(nameRef) == CFStringGetTypeID()) {
                    CFStringGetCString((CFStringRef)nameRef, dst, 64, kCFStringEncodingUTF8);
                }
                if (!dst[0]) snprintf(dst, 64, "sensor%d", g_temp_count);
                g_temp_values[g_temp_count] = v;
                g_temp_count++;
            }
            CFRelease(ev);
        }
        if (nameRef) CFRelease(nameRef);
    }
    CFRelease(services);
}

int mc_temp_count(void) { return g_temp_count; }
const char *mc_temp_name(int i) { return (i >= 0 && i < g_temp_count) ? g_temp_names[i] : ""; }
double mc_temp_value(int i) { return (i >= 0 && i < g_temp_count) ? g_temp_values[i] : NAN; }

// ---------------------------------------------------------------------------
// SMC
// ---------------------------------------------------------------------------

typedef struct {
    char major, minor, build, reserved[1];
    uint16_t release;
} SMCVers;

typedef struct {
    uint16_t version, length;
    uint32_t cpuPLimit, gpuPLimit, memPLimit;
} SMCPLimit;

typedef struct {
    uint32_t dataSize;
    uint32_t dataType;
    char dataAttributes;
} SMCKeyInfo;

typedef struct {
    uint32_t key;
    SMCVers vers;
    SMCPLimit pLimitData;
    SMCKeyInfo keyInfo;
    char result, status, data8;
    uint32_t data32;
    unsigned char bytes[32];
} SMCKeyData;

#define SMC_KERNEL_INDEX 2
#define SMC_CMD_READ_BYTES 5
#define SMC_CMD_READ_KEYINFO 9

static io_connect_t g_smc = 0;
static int g_smc_failed = 0;

static uint32_t fourcc(const char *s) {
    return ((uint32_t)(unsigned char)s[0] << 24) | ((uint32_t)(unsigned char)s[1] << 16) |
           ((uint32_t)(unsigned char)s[2] << 8) | (uint32_t)(unsigned char)s[3];
}

static int smc_open(void) {
    if (g_smc) return 1;
    if (g_smc_failed) return 0;
    io_service_t svc = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("AppleSMC"));
    if (!svc) { g_smc_failed = 1; return 0; }
    kern_return_t kr = IOServiceOpen(svc, mach_task_self(), 0, &g_smc);
    IOObjectRelease(svc);
    if (kr != KERN_SUCCESS) { g_smc_failed = 1; g_smc = 0; return 0; }
    return 1;
}

static int smc_call(SMCKeyData *in, SMCKeyData *out) {
    size_t outSize = sizeof(SMCKeyData);
    return IOConnectCallStructMethod(g_smc, SMC_KERNEL_INDEX, in, sizeof(SMCKeyData), out, &outSize) == KERN_SUCCESS;
}

double mc_smc_read(const char *key) {
    if (!key || strlen(key) != 4 || !smc_open()) return NAN;
    SMCKeyData in, out;
    memset(&in, 0, sizeof in);
    memset(&out, 0, sizeof out);
    in.key = fourcc(key);
    in.data8 = SMC_CMD_READ_KEYINFO;
    if (!smc_call(&in, &out) || out.result != 0) return NAN;
    uint32_t size = out.keyInfo.dataSize;
    uint32_t type = out.keyInfo.dataType;
    in.keyInfo.dataSize = size;
    in.data8 = SMC_CMD_READ_BYTES;
    memset(&out, 0, sizeof out);
    if (!smc_call(&in, &out) || out.result != 0) return NAN;
    const unsigned char *b = out.bytes;
    if (type == fourcc("flt ") && size == 4) {
        float f;
        memcpy(&f, b, 4);
        return f;
    }
    if (type == fourcc("fpe2") && size == 2) return ((b[0] << 8) | b[1]) / 4.0;
    if (type == fourcc("sp78") && size == 2) return (int16_t)((b[0] << 8) | b[1]) / 256.0;
    if (type == fourcc("ui8 ") && size >= 1) return b[0];
    if (type == fourcc("ui16") && size == 2) return (b[0] << 8) | b[1];
    if (type == fourcc("ui32") && size == 4) return (double)(((uint32_t)b[0] << 24) | ((uint32_t)b[1] << 16) | ((uint32_t)b[2] << 8) | b[3]);
    return NAN;
}

#define SMC_CMD_READ_INDEX 8

int mc_smc_key_count(void) {
    double n = mc_smc_read("#KEY");
    return isnan(n) ? 0 : (int)n;
}

int mc_smc_key_at(int index, char *out) {
    if (!smc_open()) return 0;
    SMCKeyData in, o;
    memset(&in, 0, sizeof in);
    memset(&o, 0, sizeof o);
    in.data8 = SMC_CMD_READ_INDEX;
    in.data32 = (uint32_t)index;
    if (!smc_call(&in, &o) || o.result != 0) return 0;
    out[0] = (char)(o.key >> 24);
    out[1] = (char)(o.key >> 16);
    out[2] = (char)(o.key >> 8);
    out[3] = (char)o.key;
    out[4] = 0;
    return 1;
}

int mc_fan_count(void) {
    double n = mc_smc_read("FNum");
    return isnan(n) ? 0 : (int)n;
}

double mc_fan_rpm(int index) {
    if (index < 0 || index > 9) return NAN;
    char key[5] = {'F', (char)('0' + index), 'A', 'c', 0};
    return mc_smc_read(key);
}

// ---------------------------------------------------------------------------
// Network link status
// ---------------------------------------------------------------------------

int mc_link_status(const char *ifname) {
    int fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (fd < 0) return -1;
    struct ifreq ifr;
    memset(&ifr, 0, sizeof ifr);
    strlcpy(ifr.ifr_name, ifname, sizeof ifr.ifr_name);
    if (ioctl(fd, SIOCGIFFLAGS, &ifr) < 0) { close(fd); return -1; }
    if (!(ifr.ifr_flags & IFF_UP)) { close(fd); return 0; }
    struct ifmediareq ifmr;
    memset(&ifmr, 0, sizeof ifmr);
    strlcpy(ifmr.ifm_name, ifname, sizeof ifmr.ifm_name);
    int result = (ifr.ifr_flags & IFF_RUNNING) ? 2 : 1;
    if (ioctl(fd, SIOCGIFMEDIA, &ifmr) == 0 && (ifmr.ifm_status & IFM_AVALID)) {
        result = (ifmr.ifm_status & IFM_ACTIVE) ? 2 : 1;
    }
    close(fd);
    return result;
}

// ---------------------------------------------------------------------------
// NVMe SMART (no root needed)
// ---------------------------------------------------------------------------

static double u128_low(const uint64_t v[2]) { return (double)v[0] + (double)v[1] * 18446744073709551616.0; }

int mc_ssd_health(int index, MCSSDHealth *out) {
    memset(out, 0, sizeof *out);
    CFMutableDictionaryRef match = IOServiceMatching("IOService");
    const void *pk[] = {CFSTR("NVMe SMART Capable")};
    const void *pv[] = {kCFBooleanTrue};
    CFDictionaryRef props = CFDictionaryCreate(NULL, pk, pv, 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    CFDictionarySetValue(match, CFSTR(kIOPropertyMatchKey), props);
    CFRelease(props);
    io_iterator_t iter = 0;
    if (IOServiceGetMatchingServices(kIOMainPortDefault, match, &iter) != KERN_SUCCESS) return 0;
    io_object_t disk = 0;
    int i = 0, ok = 0;
    while ((disk = IOIteratorNext(iter))) {
        if (i++ != index) { IOObjectRelease(disk); continue; }
        IOCFPlugInInterface **plugin = NULL;
        IONVMeSMARTInterface **smart = NULL;
        SInt32 score = 0;
        if (IOCreatePlugInInterfaceForService(disk, kIONVMeSMARTUserClientTypeID, kIOCFPlugInInterfaceID, &plugin, &score) == kIOReturnSuccess && plugin) {
            if ((*plugin)->QueryInterface(plugin, CFUUIDGetUUIDBytes(kIONVMeSMARTInterfaceID), (LPVOID *)&smart) == S_OK && smart) {
                NVMeSMARTData d;
                memset(&d, 0, sizeof d);
                if ((*smart)->SMARTReadData(smart, &d) == kIOReturnSuccess) {
                    out->percentUsed = d.PERCENTAGE_USED;
                    out->availableSpare = d.AVAILABLE_SPARE;
                    out->spareThreshold = d.AVAILABLE_SPARE_THRESHOLD;
                    out->criticalWarning = d.CRITICAL_WARNING;
                    out->temperature = d.TEMPERATURE > 0 ? d.TEMPERATURE - 273.15 : NAN;
                    out->bytesRead = u128_low(d.DATA_UNITS_READ) * 512000.0;
                    out->bytesWritten = u128_low(d.DATA_UNITS_WRITTEN) * 512000.0;
                    out->powerOnHours = u128_low(d.POWER_ON_HOURS);
                    out->powerCycles = u128_low(d.POWER_CYCLES);
                    out->unsafeShutdowns = u128_low(d.UNSAFE_SHUTDOWNS);
                    out->mediaErrors = u128_low(d.MEDIA_ERRORS);
                    ok = 1;
                }
                (*smart)->Release(smart);
            }
            IODestroyPlugInInterface(plugin);
        }
        CFTypeRef model = IORegistryEntrySearchCFProperty(disk, kIOServicePlane, CFSTR("Model Number"), kCFAllocatorDefault,
                                                          kIORegistryIterateRecursively | kIORegistryIterateParents);
        if (model && CFGetTypeID(model) == CFStringGetTypeID()) {
            CFStringGetCString((CFStringRef)model, out->model, sizeof out->model, kCFStringEncodingUTF8);
            // trim trailing spaces
            for (int k = (int)strlen(out->model) - 1; k >= 0 && out->model[k] == ' '; k--) out->model[k] = 0;
        }
        if (model) CFRelease(model);
        IOObjectRelease(disk);
        break;
    }
    IOObjectRelease(iter);
    return ok;
}
