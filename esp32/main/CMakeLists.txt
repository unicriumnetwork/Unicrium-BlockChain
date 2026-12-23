idf_component_register(SRCS "main.c" "validator.c"
                       REQUIRES unicrium_light espressif__libsodium esp_wifi esp_netif esp_event nvs_flash esp_http_client json esp_timer mbedtls ucrust)
