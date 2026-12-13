#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "ferogram.h"

static int fail(const char *what) {
    fprintf(stderr, "%s: %s (code %d, rpc %d)\n", what, fg_last_error_message(),
            fg_last_error_code(), fg_last_rpc_code());
    return 1;
}

int main(void) {
    const char *api_id = getenv("FG_API_ID");
    const char *api_hash = getenv("FG_API_HASH");
    const char *token = getenv("FG_BOT_TOKEN");
    if (!api_id || !api_hash || !token) {
        fprintf(stderr, "set FG_API_ID, FG_API_HASH and FG_BOT_TOKEN\n");
        return 2;
    }

    char cfg[512];
    snprintf(cfg, sizeof cfg,
             "{\"api_id\":%s,\"api_hash\":\"%s\",\"session_path\":\"echo_bot_c.session\"}",
             api_id, api_hash);

    fg_client *c = NULL;
    if (fg_client_new(cfg, &c) < 0) return fail("fg_client_new");
    if (fg_connect(c) < 0) return fail("fg_connect");

    fg_buf out = {0};
    char args[256];
    snprintf(args, sizeof args, "{\"token\":\"%s\"}", token);
    if (fg_call(c, "bot_sign_in", args, &out) < 0) return fail("bot_sign_in");
    fg_buf_free(&out);

    if (fg_call(c, "get_me", NULL, &out) < 0) return fail("get_me");
    printf("get_me: %s\n", (const char *)out.data);
    fg_buf_free(&out);

    for (;;) {
        int32_t rc = fg_next_update(c, 5000, &out);
        if (rc == FG_TIMEOUT) continue;
        if (rc < 0) return fail("fg_next_update");

        const char *json = (const char *)out.data;
        printf("update: %s\n", json);
        const char *p = strstr(json, "\"chat_id\":");
        if (strstr(json, "\"type\":\"new_message\"") && strstr(json, "\"outgoing\":false") && p) {
            long long chat_id = 0;
            sscanf(p + 10, "%lld", &chat_id);
            snprintf(args, sizeof args, "{\"peer\":\"%lld\",\"text\":\"pong\"}", chat_id);
            fg_buf reply = {0};
            if (fg_call(c, "send_message", args, &reply) < 0) fail("send_message");
            fg_buf_free(&reply);
        }
        fg_buf_free(&out);
    }
}
