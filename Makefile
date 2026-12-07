# ps5dl - build
#
#   make          -> ps5dl.elf (PS5 payload). Needs the PS5 payload SDK:
#                    https://github.com/ps5-payload-dev/sdk  (set PS5_PAYLOAD_SDK)
#   make native   -> ps5dl-native, the same program for Linux, for testing:
#                    ./ps5dl-native <dir>   uses <dir> instead of /data/ps5dl
#
# mbedTLS is downloaded and configured automatically into third_party/.

PS5_PAYLOAD_SDK ?= /opt/ps5-payload-sdk
MBEDTLS_VER     ?= 3.6.4
MBEDTLS_URL     := https://github.com/Mbed-TLS/mbedtls/releases/download/mbedtls-$(MBEDTLS_VER)/mbedtls-$(MBEDTLS_VER).tar.bz2

TP          := third_party
MBED_SRC    := $(TP)/mbedtls-$(MBEDTLS_VER)
MBED_PS5    := $(TP)/build-ps5
MBED_NATIVE := $(TP)/build-native
MBED_LIBS   := libmbedtls.a libmbedx509.a libmbedcrypto.a
LDLIBS      := -lmbedtls -lmbedx509 -lmbedcrypto -lpthread

all: ps5dl.elf

# --- mbedTLS: download, configure (no platform entropy/net/fs; we supply them)
$(MBED_SRC)/.configured:
	mkdir -p $(TP)
	curl -fL -o $(TP)/mbedtls-$(MBEDTLS_VER).tar.bz2 $(MBEDTLS_URL)
	tar xjf $(TP)/mbedtls-$(MBEDTLS_VER).tar.bz2 -C $(TP)
	cd $(MBED_SRC) && \
	  python3 scripts/config.py set MBEDTLS_ENTROPY_HARDWARE_ALT && \
	  python3 scripts/config.py set MBEDTLS_NO_PLATFORM_ENTROPY && \
	  python3 scripts/config.py unset MBEDTLS_TIMING_C && \
	  python3 scripts/config.py unset MBEDTLS_NET_C && \
	  python3 scripts/config.py unset MBEDTLS_FS_IO && \
	  python3 scripts/config.py unset MBEDTLS_PSA_ITS_FILE_C && \
	  python3 scripts/config.py unset MBEDTLS_PSA_CRYPTO_STORAGE_C
	touch $@

$(MBED_PS5)/.built: $(MBED_SRC)/.configured
	mkdir -p $(MBED_PS5)
	cp -r $(MBED_SRC)/. $(MBED_PS5)/
	$(MAKE) -C $(MBED_PS5)/library CC=$(PS5_PAYLOAD_SDK)/bin/prospero-clang \
	  AR=$(PS5_PAYLOAD_SDK)/bin/prospero-ar CFLAGS=-O2 $(MBED_LIBS)
	touch $@

$(MBED_NATIVE)/.built: $(MBED_SRC)/.configured
	mkdir -p $(MBED_NATIVE)
	cp -r $(MBED_SRC)/. $(MBED_NATIVE)/
	$(MAKE) -C $(MBED_NATIVE)/library CC=cc CFLAGS="-O2 -fPIC" $(MBED_LIBS)
	touch $@

# --- ps5dl
src/webui.h: src/webui.html tools/gen_webui.py
	python3 tools/gen_webui.py

ps5dl.elf: src/ps5dl.c src/cacert.h src/webui.h $(MBED_PS5)/.built
	$(PS5_PAYLOAD_SDK)/bin/prospero-clang -O2 -Wall -I$(MBED_PS5)/include -o $@ src/ps5dl.c \
	  -L$(MBED_PS5)/library $(LDLIBS)
	$(PS5_PAYLOAD_SDK)/bin/prospero-strip $@

ps5dl-native: src/ps5dl.c src/cacert.h src/webui.h $(MBED_NATIVE)/.built
	cc -O1 -g -Wall -DNATIVE -I$(MBED_NATIVE)/include -o $@ src/ps5dl.c \
	  -L$(MBED_NATIVE)/library $(LDLIBS)

native: ps5dl-native

clean:
	rm -f ps5dl.elf ps5dl-native src/webui.h

distclean: clean
	rm -rf $(TP)

.PHONY: all native clean distclean
