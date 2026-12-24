#include <dispatch/dispatch.h>
#include <string.h>
#include <sys/uio.h>
#include <vmnet/vmnet.h>
#include <xpc/xpc.h>

typedef struct {
    char start[64];
    char end[64];
    char mask[64];
    char host[64];
    char mac[64];
    uint64_t mtu;
    int status;
} solstice_vmnet_info;

static void copy_key(char *to, size_t size, xpc_object_t dict, const char *key) {
    const char *value = dict ? xpc_dictionary_get_string(dict, key) : NULL;
    if (value) {
        strlcpy(to, value, size);
    }
}

static void stop_interface(interface_ref ref) {
    dispatch_queue_t queue = dispatch_queue_create("solstice.vmnet.stop", DISPATCH_QUEUE_SERIAL);
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    if (vmnet_stop_interface(ref, queue, ^(vmnet_return_t status) {
        (void)status;
        dispatch_semaphore_signal(done);
    }) == VMNET_SUCCESS) {
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    }
    dispatch_release(done);
    dispatch_release(queue);
}

void *solstice_vmnet_open(int mode, const char *interface, const char *network_id,
                          const char *host, const char *mask, const char *end,
                          solstice_vmnet_info *info) {
    memset(info, 0, sizeof(*info));
    xpc_object_t desc = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_uint64(desc, vmnet_operation_mode_key, (uint64_t)mode);
    xpc_dictionary_set_bool(desc, vmnet_allocate_mac_address_key, false);
    if (mode == VMNET_BRIDGED_MODE) {
        xpc_dictionary_set_string(desc, vmnet_shared_interface_name_key, interface);
    } else if (mode == VMNET_HOST_MODE) {
        xpc_dictionary_set_string(desc, vmnet_network_identifier_key, network_id);
        xpc_dictionary_set_string(desc, vmnet_host_ip_address_key, host);
        xpc_dictionary_set_string(desc, vmnet_host_subnet_mask_key, mask);
        // The host-only address keys alone may be ignored by vmnet_start_interface.
        // Supply the full range too, even though an identified host network has no DHCP.
        xpc_dictionary_set_string(desc, vmnet_start_address_key, host);
        xpc_dictionary_set_string(desc, vmnet_end_address_key, end);
        xpc_dictionary_set_string(desc, vmnet_subnet_mask_key, mask);
    } else {
        xpc_dictionary_set_string(desc, vmnet_start_address_key, host);
        xpc_dictionary_set_string(desc, vmnet_end_address_key, end);
        xpc_dictionary_set_string(desc, vmnet_subnet_mask_key, mask);
    }
    dispatch_queue_t queue = dispatch_queue_create("solstice.vmnet", DISPATCH_QUEUE_SERIAL);
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block xpc_object_t params = NULL;
    interface_ref ref = vmnet_start_interface(desc, queue, ^(vmnet_return_t status, xpc_object_t result) {
        info->status = (int)status;
        if (result) params = xpc_retain(result);
        dispatch_semaphore_signal(done);
    });
    xpc_release(desc);
    if (!ref) {
        info->status = VMNET_FAILURE;
        dispatch_release(done);
        dispatch_release(queue);
        return NULL;
    }
    dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
    dispatch_release(done);
    dispatch_release(queue);
    if (info->status != VMNET_SUCCESS) {
        stop_interface(ref);
        if (params) xpc_release(params);
        return NULL;
    }
    copy_key(info->start, sizeof(info->start), params, vmnet_start_address_key);
    copy_key(info->end, sizeof(info->end), params, vmnet_end_address_key);
    copy_key(info->mask, sizeof(info->mask), params, vmnet_subnet_mask_key);
    copy_key(info->host, sizeof(info->host), params, vmnet_host_ip_address_key);
    copy_key(info->mac, sizeof(info->mac), params, vmnet_mac_address_key);
    if (params) info->mtu = xpc_dictionary_get_uint64(params, vmnet_mtu_key);
    if (params) xpc_release(params);
    return ref;
}

int solstice_vmnet_read(void *ref, unsigned char *bytes, size_t capacity, size_t *length) {
    struct iovec iov = { .iov_base = bytes, .iov_len = capacity };
    struct vmpktdesc packet = { .vm_pkt_size = capacity, .vm_pkt_iov = &iov, .vm_pkt_iovcnt = 1, .vm_flags = 0 };
    int count = 1;
    int status = (int)vmnet_read((interface_ref)ref, &packet, &count);
    *length = count ? packet.vm_pkt_size : 0;
    return status;
}

int solstice_vmnet_write(void *ref, const unsigned char *bytes, size_t length) {
    struct iovec iov = { .iov_base = (void *)bytes, .iov_len = length };
    struct vmpktdesc packet = { .vm_pkt_size = length, .vm_pkt_iov = &iov, .vm_pkt_iovcnt = 1, .vm_flags = 0 };
    int count = 1;
    return (int)vmnet_write((interface_ref)ref, &packet, &count);
}

void solstice_vmnet_close(void *ref) {
    stop_interface((interface_ref)ref);
}
