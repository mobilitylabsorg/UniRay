# uniray-ovpn, the OpenVPN client behind uniray-engine (see uniray-ovpn.cpp),
# on the OpenVPN 3 core. scripts/build-ovpn.sh fetches the core at its pinned
# commit and builds this with -DOPENVPN3_DIR=<core source>.
cmake_minimum_required(VERSION 3.13...3.28)
project(uniray-ovpn CXX C)

if (NOT OPENVPN3_DIR)
    message(FATAL_ERROR "set OPENVPN3_DIR to the OpenVPN 3 core source")
endif ()
list(APPEND CMAKE_MODULE_PATH ${OPENVPN3_DIR}/cmake)
include(findcoredeps)

# External PKI (a hardware key, --external-pki): the core's OpenSSL 3
# provider for keys it does not hold, as its own ovpncli builds it.
add_library(xkey STATIC
        ${OPENVPN3_DIR}/openvpn/openssl/xkey/xkey_helper.c
        ${OPENVPN3_DIR}/openvpn/openssl/xkey/xkey_provider.c)
target_compile_definitions(xkey INTERFACE -DENABLE_EXTERNAL_PKI)
add_ssl_library(xkey)

add_executable(uniray-ovpn uniray-ovpn.cpp)
target_link_libraries(uniray-ovpn xkey)
add_core_dependencies(uniray-ovpn)

# Windows: the TAP driver's header the core's Windows code includes (win/).
if (WIN32)
    target_include_directories(uniray-ovpn PRIVATE ${CMAKE_CURRENT_SOURCE_DIR}/win)
endif ()
