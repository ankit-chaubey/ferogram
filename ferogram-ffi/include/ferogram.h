/* C ABI for ferogram. The JSON methods and update types are described in docs/abi.md. */
#ifndef FEROGRAM_H
#define FEROGRAM_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define FG_ABI_VERSION 1u

/* 0 is ok, positive is a result that is not an error, negative is an error. */
#define FG_OK                 0
#define FG_TIMEOUT            1   /* fg_next_update: nothing arrived in time */
#define FG_ERR_INVALID_ARG   (-1)
#define FG_ERR_PANIC         (-2)
#define FG_ERR_RPC           (-3) /* Telegram rejected it, see fg_last_rpc_code */
#define FG_ERR_IO            (-4)
#define FG_ERR_DESERIALIZE   (-5)
#define FG_ERR_NOT_CONNECTED (-6)
#define FG_ERR_CLOSED        (-7) /* disconnected, or the update stream ended */
#define FG_ERR_DROPPED       (-8)
#define FG_ERR_AUTH          (-9) /* wrong code, sign up required, and so on */
#define FG_ERR_ALREADY_INIT  (-10)
#define FG_ERR_WRONG_THREAD  (-11)
#define FG_ERR_CONNECT       (-12)
#define FG_ERR_UNKNOWN_METHOD (-13)
#define FG_ERR_PEER          (-14)
#define FG_ERR_OTHER         (-100)

typedef struct fg_client fg_client;

/* Free it with fg_buf_free. Text results end with a NUL that len does not count. */
typedef struct fg_buf {
    uint8_t *data;
    size_t   len;
    size_t   cap;
} fg_buf;

/* On error, data is JSON like {"code":-3,"rpc_code":420,"message":"..."}.
 * data is only valid during the call. It runs on a worker thread, so do not
 * call the blocking functions from it. */
typedef void (*fg_callback)(void *user_data, int32_t status,
                            const uint8_t *data, size_t len);

uint32_t    fg_abi_version(void);
const char *fg_version(void);
/* Optional. Call it before anything else to set the thread count, 0 for the default. */
int32_t     fg_init(uint32_t worker_threads);

/* The last failure on the calling thread. The message pointer is valid until
 * the next call on this thread. */
int32_t     fg_last_error_code(void);
int32_t     fg_last_rpc_code(void);
const char *fg_last_error_message(void);

void        fg_buf_free(fg_buf *buf);

/* config_json is a JSON object. api_id and api_hash are required. */
int32_t fg_client_new(const char *config_json, fg_client **out);
int32_t fg_connect(fg_client *c);
int32_t fg_connect_async(fg_client *c, fg_callback cb, void *user_data);
int32_t fg_shutdown(fg_client *c);
void    fg_client_free(fg_client *c);

/* method is a built-in name such as send_message, or a Telegram function name
 * such as messages.getHistory. args_json is a JSON object, or NULL for {}. */
int32_t fg_call(fg_client *c, const char *method, const char *args_json,
                fg_buf *out);
int32_t fg_call_async(fg_client *c, const char *method, const char *args_json,
                      fg_callback cb, void *user_data);

/* req is a serialized TL function and out is the raw TL reply. */
int32_t fg_invoke(fg_client *c, const uint8_t *req, size_t req_len,
                  fg_buf *out);
int32_t fg_invoke_async(fg_client *c, const uint8_t *req, size_t req_len,
                        fg_callback cb, void *user_data);

/* Turns {"_":"users.getUsers","id":[...]} into serialized TL for fg_invoke. */
int32_t fg_tl_encode(const char *function_json, fg_buf *out);
/* Turns the raw reply of a function, for example "users.getUsers", into JSON. */
int32_t fg_tl_decode(const char *function, const uint8_t *data, size_t len,
                     fg_buf *out);

/* timeout_ms below 0 waits forever, 0 polls. Returns FG_OK, FG_TIMEOUT or FG_ERR_CLOSED. */
int32_t fg_next_update(fg_client *c, int64_t timeout_ms, fg_buf *out);
/* Calls cb with one update at a time, never concurrently. A NULL cb stops it.
 * Do not use it together with fg_next_update on the same client. */
int32_t fg_set_update_callback(fg_client *c, fg_callback cb, void *user_data);

#ifdef __cplusplus
}
#endif
#endif /* FEROGRAM_H */
