#ifndef CSENSORS_H
#define CSENSORS_H

#ifdef __cplusplus
extern "C" {
#endif

/// Re-reads all HID temperature sensors (Apple Silicon and newer Intel Macs).
void mc_temps_refresh(void);
int mc_temp_count(void);
const char *mc_temp_name(int index);
double mc_temp_value(int index);

/// Reads a numeric SMC key (e.g. "F0Ac", "TC0P"). Returns NAN when unavailable.
double mc_smc_read(const char *key);
/// Number of fans reported by SMC (0 on fanless Macs).
int mc_fan_count(void);
/// Current fan speed in RPM, NAN if unavailable.
double mc_fan_rpm(int index);

/// Number of SMC keys, and the four-character key at an index (writes 5 bytes incl. NUL). Returns 0 on failure.
int mc_smc_key_count(void);
int mc_smc_key_at(int index, char *out);

/// NVMe SMART health of the index-th SMART-capable SSD (0 = usually the internal one).
typedef struct {
    int percentUsed;          // wear, % of rated endurance consumed
    int availableSpare;       // %
    int spareThreshold;       // %
    int criticalWarning;      // bit field, 0 = OK
    double temperature;       // °C
    double bytesRead;
    double bytesWritten;
    double powerOnHours;
    double powerCycles;
    double unsafeShutdowns;
    double mediaErrors;
    char model[64];
} MCSSDHealth;

/// Returns 1 on success.
int mc_ssd_health(int index, MCSSDHealth *out);

/// Link state of a network interface: -1 unknown interface, 0 administratively down,
/// 1 up but no carrier ("status: inactive" in ifconfig), 2 up and active.
int mc_link_status(const char *ifname);

#ifdef __cplusplus
}
#endif

#endif
