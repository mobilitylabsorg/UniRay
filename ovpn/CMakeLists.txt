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

# OpenSSL through CMake's FindOpenSSL, as the core found it before 3.10: it
# takes OPENSSL_ROOT_DIR (the OpenSSL scripts/build-ovpn.sh builds for
# Windows, Android and macOS) and OPENSSL_USE_STATIC_LIBS (the static Linux
# binary). The core's own add_ssl_library asks pkg-config, which gives the
# shared libraries and knows nothing of those.
function(add_ssl_library target)
    find_package(OpenSSL REQUIRED)
    target_compile_definitions(${target} PRIVATE -DUSE_OPENSSL)
    target_link_libraries(${target} OpenSSL::SSL)
endfunction()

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
