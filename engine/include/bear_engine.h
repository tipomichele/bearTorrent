#ifndef BEAR_ENGINE_H
#define BEAR_ENGINE_H
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

typedef struct BearMeta BearMeta;
typedef struct BearDownload BearDownload;
typedef struct BearCancel BearCancel;
typedef struct BearSeeder BearSeeder;

typedef struct BearFile {
    const uint8_t *path;
    size_t path_len;
    uint64_t length;
    bool padding;
} BearFile;

typedef struct BearProgress {
    uint64_t verified;
    uint64_t total;
    uint64_t received; // Payload bytes received over TCP, including boundary fragments.
    uint64_t checked; // Complete verified pieces, including skipped boundary bytes.
} BearProgress;

enum {
    BEAR_OK = 0,
    BEAR_INVALID = 1,
    BEAR_IO = 2,
    BEAR_NEED_PEER = 3,
    BEAR_UNAVAILABLE = 4,
    BEAR_NETWORK = 5,
    BEAR_CANCELLED = 6
};

// Each handle belongs to one caller. Serialize access, including destruction.
// Inputs are borrowed only for the duration of a call. NULL signals failure.
BearMeta *bear_parse(const uint8_t *data, size_t len);
void bear_meta_free(BearMeta *meta);
// Borrowed UTF-8 metadata. The hash contains exactly 20 bytes.
const uint8_t *bear_info_hash(const BearMeta *meta);
const uint8_t *bear_name(const BearMeta *meta, size_t *len);
size_t bear_tracker_count(const BearMeta *meta);
// Returns an owned URL for the platform HTTP client. NULL for unsupported trackers.
typedef struct BearAnnounce {
    uint64_t downloaded, uploaded, left;
    uint16_t port;
} BearAnnounce;
char *bear_announce(const BearMeta *meta, size_t index, const uint8_t *peer_id, BearAnnounce stats);
void bear_url_free(char *url);
// Writes at most capacity IPv4 addresses. Each entry is a NUL-terminated IP:port.
typedef struct BearAddress { char text[22]; } BearAddress;
size_t bear_peers(const uint8_t *data, size_t len, BearAddress *out, size_t capacity);
size_t bear_file_count(const BearMeta *meta);
// Path is UTF-8, not NUL-terminated. Valid until bear_meta_free.
int32_t bear_file(const BearMeta *meta, size_t index, BearFile *out);
// Downloads own their metadata. The caller may free meta after opening.
// root is an absolute UTF-8 path. selected contains original file indices.
BearDownload *bear_open(const BearMeta *meta, const char *root,
                        const size_t *selected, size_t count);
void bear_download_free(BearDownload *download);
// Acquire before starting the worker. The handle outlives the download and
// bear_cancel may run concurrently with peer calls. Cancellation is one-shot.
// Free the handle only after all calls to bear_cancel have returned.
BearCancel *bear_download_cancel_handle(const BearDownload *download);
void bear_cancel(const BearCancel *handle);
void bear_cancel_free(BearCancel *handle);
// Reserve the port before announcing. After the last piece, transfer the
// listener to a seeder. The seeder owns its storage and outlives the download.
uint16_t bear_listen(BearDownload *download);
BearSeeder *bear_seed(BearDownload *download, const uint8_t *peer_id, uint64_t limit_bps);
void bear_seed_free(BearSeeder *seed);
void bear_seed_limit(BearSeeder *seed, uint64_t limit_bps);
uint64_t bear_seed_uploaded(const BearSeeder *seed);
size_t bear_seed_peers(const BearSeeder *seed);
// Blocking discovery. A private torrent always returns zero DHT peers.
size_t bear_udp(const BearMeta *meta, size_t index, const uint8_t *peer_id,
                BearAnnounce stats, BearAddress *out, size_t capacity);
size_t bear_dht(const BearMeta *meta, const uint8_t *node_id, BearAddress *out, size_t capacity);
uint64_t bear_total(const BearMeta *meta);
// address is a numeric IP and port. peer_id points to 20 bytes.
int32_t bear_connect(BearDownload *download, const char *address, const uint8_t *peer_id);
// Queue up to 40 addresses. Pass count=0 to keep trying the remaining peers.
// BEAR_NETWORK means one probe failed. BEAR_NEED_PEER means the queue is empty.
int32_t bear_next_peer(BearDownload *download, const BearAddress *addresses, size_t count,
                       const uint8_t *peer_id);
void bear_disconnect(BearDownload *download);
// Blocking. Run on a worker thread. Stop calling when verified == total.
// BEAR_NEED_PEER means the next piece is missing locally.
int32_t bear_step(BearDownload *download, BearProgress *out);

#ifdef __cplusplus
}
#endif
#endif
