/* Offline smoke test; needs no Telegram account. */
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "ferogram.h"

#define CHECK(c) do { if (!(c)) { fprintf(stderr, "FAIL line %d: %s\n", __LINE__, #c); return 1; } } while (0)

int main(void) {
    CHECK(fg_abi_version() == FG_ABI_VERSION);
    printf("ferogram-ffi %s (abi %u)\n", fg_version(), fg_abi_version());

    CHECK(fg_init(2) == FG_OK);
    CHECK(fg_init(2) == FG_ERR_ALREADY_INIT);

    fg_client *c = NULL;
    CHECK(fg_client_new("{not json", &c) == FG_ERR_INVALID_ARG);
    CHECK(c == NULL);
    CHECK(strstr(fg_last_error_message(), "bad config") != NULL);
    CHECK(fg_client_new("{\"api_id\":0,\"api_hash\":\"x\"}", &c) == FG_ERR_INVALID_ARG);
    CHECK(fg_client_new(NULL, &c) == FG_ERR_INVALID_ARG);

    CHECK(fg_client_new("{\"api_id\":12345,\"api_hash\":\"abcdef\",\"socks5\":null}", &c) == FG_OK);
    CHECK(c != NULL);

    fg_buf out = {0};
    CHECK(fg_call(c, "get_me", NULL, &out) == FG_ERR_NOT_CONNECTED);
    CHECK(fg_last_error_code() == FG_ERR_NOT_CONNECTED);
    CHECK(fg_call(NULL, "get_me", NULL, &out) == FG_ERR_INVALID_ARG);
    uint8_t req[4] = {1, 2, 3, 4};
    CHECK(fg_invoke(c, req, 4, &out) == FG_ERR_NOT_CONNECTED);
    CHECK(fg_invoke(c, req, 2, &out) == FG_ERR_INVALID_ARG);
    CHECK(fg_next_update(c, 0, &out) == FG_ERR_NOT_CONNECTED);
    CHECK(fg_set_update_callback(c, NULL, NULL) == FG_OK);

    fg_buf_free(&out);
    fg_buf_free(&out);
    fg_buf_free(NULL);

    CHECK(fg_call(c, "tl_info", NULL, &out) == FG_OK);
    CHECK(strstr((const char *)out.data, "\"functions\"") != NULL);
    printf("schema: %s\n", (const char *)out.data);
    fg_buf_free(&out);
    CHECK(fg_call(c, "tl_describe", "{\"name\":\"messages.sendMessage\"}", &out) == FG_OK);
    CHECK(strstr((const char *)out.data, "random_id") != NULL);
    fg_buf_free(&out);
    CHECK(fg_call(c, "tl_describe", "{\"name\":\"nope\"}", &out) == FG_ERR_UNKNOWN_METHOD);
    CHECK(fg_call(c, "messages.getHistory", "{}", &out) == FG_ERR_NOT_CONNECTED);

    CHECK(fg_tl_encode("{\"_\":\"users.getUsers\",\"id\":[\"inputUserSelf\"]}", &out) == FG_OK);
    CHECK(out.len == 16);
    CHECK(out.data[4] == 0x15 && out.data[5] == 0xc4 && out.data[6] == 0xb5 && out.data[7] == 0x1c);
    CHECK(out.data[8] == 1 && out.data[12] == 0x3f && out.data[15] == 0xf7);
    fg_buf_free(&out);
    CHECK(fg_tl_encode("{\"_\":\"users.getUsers\"}", &out) == FG_ERR_INVALID_ARG);
    CHECK(strstr(fg_last_error_message(), "missing parameter") != NULL);
    CHECK(fg_tl_encode("{\"_\":\"no.such\"}", &out) == FG_ERR_INVALID_ARG);

    const uint8_t yes[4] = {0xb5, 0x75, 0x72, 0x99};
    CHECK(fg_tl_decode("account.checkUsername", yes, 4, &out) == FG_OK);
    CHECK(strcmp((const char *)out.data, "true") == 0);
    fg_buf_free(&out);
    CHECK(fg_tl_decode("account.checkUsername", yes, 2, &out) == FG_ERR_DESERIALIZE);

    CHECK(fg_shutdown(c) == FG_OK);
    fg_client_free(c);
    fg_client_free(NULL);

    printf("smoke: OK\n");
    return 0;
}
