// uniray-ovpn: an OpenVPN client (the OpenVPN 3 core) without a TUN device.
// uniray-engine runs it as its child and puts the tunnel behind Xray: the
// core reads and writes IP packets on a socket the engine holds the other end
// of, and the engine's userspace stack (gVisor) turns them into connections.
//
// Usage: uniray-ovpn --config <file.ovpn> (--packet-fd <fd> | --packet-udp <port>)
//                    [--server <address> --port <port> [--proto udp|tcp]]
//                    [--otp-mode <mode>] [--external-pki <alias>]
//
// --packet-fd (Unix): a datagram socket inherited from the engine.
// --packet-udp (Windows, which has no socketpair to inherit): the engine's UDP
// port on 127.0.0.1. The first datagram is the token (a line after the login and cookie on stdin);
// the engine takes packets from that sender only, and sends to it.
//
// --server connects there instead of the profile's remote: the address the
// app resolved it to, or a loopback port where Xray forwards to the server
// through another server in front of it.
//
// --external-pki: the client certificate and its key are on a hardware key
// the engine reaches (engine/pki.go), not in the profile. OpenVPN 3's
// External PKI asks for the certificate and each signature; they are asked
// of the engine on stdout and answered on stdin (see below).
//
// - The profile is read once and removed (it may hold keys).
// - The credentials come on stdin, a line each: the username, the password,
//   the CRV1 cookie (empty on the first connection). When "otp" is reported,
//   the engine writes a fresh code on stdin.
//   Nothing secret goes on the command line, which other users can read.
// - It reports on stdout, a line each, what the engine needs:
//     tun <mtu>            then the tunnel's settings, until "established":
//     address <ip>/<prefix>
//     route <net>/<prefix>
//     dns <ip>
//     domain <suffix>
//     established
//     connected            the tunnel is up (again)
//     otp                  request the configured one-time code
//     challenge <cookie>   reconnect with this CRV1 cookie on stdin
//     reconnecting
//     pki-cert             External PKI: the engine answers on stdin
//                          "pki-cert <DER, base64> [<CA DER, base64> ...]"
//                          (the certificate and the chain to send after it)
//                          or "pki-error <message>"
//     pki-sign <algorithm> <hashalg|-> <saltlen|-> <data, base64>
//                          answered "pki-sig <base64>" or "pki-error <message>"
//                          (ExternalPKISignRequest: for ECDSA the signature
//                          is DER; with a hashalg the data is the message)
//     error <message>      fatal: it exits after this
//   The log goes to stderr.
// - It exits when stdin closes: the engine is gone. It does not depend on the
//   core to wind down: a few seconds after stdin closes, or at once on SIGTERM,
//   the process ends however the core is doing, so that no stale client is left
//   to fight the next one for the server's session.
//
// The core asks for a TUN through TunBuilderBase (USE_TUN_BUILDER, as on
// Android and iOS); tun_builder_establish hands it the packet socket, which
// it reads and writes like a TUN's file descriptor. On Windows the core's TUN
// client for that wants a POSIX descriptor, so there PacketTun, given to the
// core as an external TUN factory, does the same on the UDP socket.

// The core's TUN abstraction on every platform, not only Android and iOS.
#define USE_TUN_BUILDER
#if defined(_WIN32) || defined(__APPLE__)
#define OPENVPN_EXTERNAL_TUN_FACTORY
#endif
#include <client/ovpncli.cpp>
#include <openvpn/tun/builder/capture.hpp>
#if defined(__APPLE__)
#include <openvpn/tun/builder/client.hpp>
#endif

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <csignal>
#include <cstdio>
#include <fstream>
#include <iostream>
#include <mutex>
#include <sstream>
#include <string>
#include <thread>
#if !defined(_WIN32)
#include <sys/socket.h>
#include <unistd.h>
#endif

using namespace openvpn;

namespace {

std::mutex out_mutex;

void say(const std::string &line)
{
    std::lock_guard<std::mutex> lock(out_mutex);
    std::cout << line << std::endl;
}

#if defined(_WIN32)
// The tunnel's packets on a UDP socket to the engine's port on 127.0.0.1, one
// per datagram, as the TUN builder's client does on a descriptor. The core
// makes one for each connection; each greets the engine with the token.
class PacketTun : public TunClient
{
  public:
    typedef RCPtr<PacketTun> Ptr;

    PacketTun(openvpn_io::io_context &io_context, TunClientParent &parent, const ExternalTun::Config &config, TunBuilderBase *builder, unsigned short port, const std::string &token)
        : io_context(io_context), parent(parent), config(config), builder(builder), port(port), token(token), state(new TunProp::State())
    {
    }

    void tun_start(const OptionList &opt, TransportClient &transcli, CryptoDCSettings &) override
    {
        if (socket)
            return;
        try
        {
            if (!builder->tun_builder_new())
                throw Exception("tun_builder_new failed");
            parent.tun_pre_tun_config();
            TunProp::configure_builder(builder, state.get(), config.stats.get(), transcli.server_endpoint_addr(), config.tun_prop, opt, nullptr, false);

            const openvpn_io::ip::address loopback = openvpn_io::ip::address_v4::loopback();
            socket.reset(new openvpn_io::ip::udp::socket(io_context));
            socket->open(openvpn_io::ip::udp::v4());
            socket->set_option(openvpn_io::socket_base::receive_buffer_size(4 << 20));
            socket->set_option(openvpn_io::socket_base::send_buffer_size(4 << 20));
            socket->bind(openvpn_io::ip::udp::endpoint(loopback, 0));
            socket->connect(openvpn_io::ip::udp::endpoint(loopback, port));
            socket->send(openvpn_io::buffer(token));

            // Reports the settings to the engine.
            builder->tun_builder_establish();
            queue_read();
            parent.tun_connected();
        }
        catch (const std::exception &e)
        {
            stop();
            parent.tun_error(Error::TUN_SETUP_FAILED, e.what());
        }
    }

    bool tun_send(BufferAllocated &buf) override
    {
        if (halt || !socket)
            return false;
        openvpn_io::error_code error;
        socket->send(buf.const_buffer(), 0, error);
        if (config.stats && !error)
        {
            config.stats->inc_stat(SessionStats::TUN_BYTES_OUT, buf.size());
            config.stats->inc_stat(SessionStats::TUN_PACKETS_OUT, 1);
        }
        // A full buffer drops the packet, as a TUN would.
        return !error;
    }

    std::string tun_name() const override
    {
        return "uniray";
    }

    std::string vpn_ip4() const override
    {
        return state->vpn_ip4_addr.specified() ? state->vpn_ip4_addr.to_string() : "";
    }

    std::string vpn_ip6() const override
    {
        return state->vpn_ip6_addr.specified() ? state->vpn_ip6_addr.to_string() : "";
    }

    std::string vpn_gw4() const override
    {
        return state->vpn_ip4_gw.specified() ? state->vpn_ip4_gw.to_string() : "";
    }

    std::string vpn_gw6() const override
    {
        return state->vpn_ip6_gw.specified() ? state->vpn_ip6_gw.to_string() : "";
    }

    int vpn_mtu() const override
    {
        return state->mtu;
    }

    void set_disconnect() override
    {
    }

    void stop() override
    {
        if (halt)
            return;
        halt = true;
        if (socket)
        {
            openvpn_io::error_code ignored;
            socket->close(ignored);
        }
    }

  private:
    void queue_read()
    {
        (*config.frame)[Frame::READ_TUN].prepare(incoming);
        socket->async_receive((*config.frame)[Frame::READ_TUN].mutable_buffer(incoming),
                              [self = Ptr(this)](const openvpn_io::error_code &error, const size_t size)
                              {
            OPENVPN_ASYNC_HANDLER;
            self->received(error, size);
        });
    }

    void received(const openvpn_io::error_code &error, const size_t size)
    {
        if (halt)
            return;
        if (error)
        {
            parent.tun_error(Error::TUN_READ_ERROR, "packet socket: " + error.message());
            return;
        }
        incoming.set_size(size);
        if (config.stats)
        {
            config.stats->inc_stat(SessionStats::TUN_BYTES_IN, size);
            config.stats->inc_stat(SessionStats::TUN_PACKETS_IN, 1);
        }
        parent.tun_recv(incoming);
        queue_read();
    }

    openvpn_io::io_context &io_context;
    TunClientParent &parent;
    ExternalTun::Config config;
    TunBuilderBase *builder;
    unsigned short port;
    std::string token;
    TunProp::State::Ptr state;
    std::unique_ptr<openvpn_io::ip::udp::socket> socket;
    BufferAllocated incoming;
    bool halt = false;
};

class PacketTunFactory : public TunClientFactory
{
  public:
    PacketTunFactory(const ExternalTun::Config &config, TunBuilderBase *builder, unsigned short port, const std::string &token)
        : config(config), builder(builder), port(port), token(token)
    {
    }

    TunClient::Ptr new_tun_client_obj(openvpn_io::io_context &io_context, TunClientParent &parent, TransportClient *) override
    {
        return TunClient::Ptr(new PacketTun(io_context, parent, config, builder, port, token));
    }

    // The data channel's encryption is the core's own here (no DCO), which
    // has the epoch keys of data v3.
    bool supports_epoch_data() override
    {
        return true;
    }

  private:
    ExternalTun::Config config;
    TunBuilderBase *builder;
    unsigned short port;
    std::string token;
};
#endif

class Client : public ClientAPI::OpenVPNClient
{
  public:
    // packet_fd: the inherited socket (Unix); packet_port and token: the
    // engine's UDP port and the greeting (Windows).
    Client(int packet_fd, unsigned short packet_port, const std::string &token)
        : packet_fd(packet_fd), packet_port(packet_port), token(token)
    {
    }

#if defined(_WIN32)
    TunClientFactory *new_tun_factory(const ExternalTun::Config &config, const OptionList &) override
    {
        return new PacketTunFactory(config, this, packet_port, token);
    }
#elif defined(__APPLE__)
    TunClientFactory *new_tun_factory(const ExternalTun::Config &config, const OptionList &) override
    {
        // A macOS utun carries a four-byte address-family prefix. Our Unix
        // socketpair carries raw IP datagrams in both directions.
        packet_factory = TunBuilderClient::ClientConfig::new_obj();
        packet_factory->builder = this;
        packet_factory->frame = config.frame;
        packet_factory->stats = config.stats;
        packet_factory->tun_prop = config.tun_prop;
        packet_factory->tun_prefix = false;
        return packet_factory.get();
    }
#endif

    bool tun_builder_new() override
    {
        capture.reset(new TunBuilderCapture());
        return capture->tun_builder_set_mtu(1500);
    }

    bool tun_builder_set_mtu(int mtu) override
    {
        return capture->tun_builder_set_mtu(mtu);
    }

    bool tun_builder_add_address(const std::string &address, int prefix_length, const std::string &gateway, bool ipv6, bool net30) override
    {
        return capture->tun_builder_add_address(address, prefix_length, gateway, ipv6, net30);
    }

    bool tun_builder_reroute_gw(bool ipv4, bool ipv6, unsigned int flags) override
    {
        // Not ours to take: Xray routes the rest of the traffic.
        return true;
    }

    bool tun_builder_add_route(const std::string &address, int prefix_length, int metric, bool ipv6) override
    {
        return capture->tun_builder_add_route(address, prefix_length, metric, ipv6);
    }

    bool tun_builder_exclude_route(const std::string &address, int prefix_length, int metric, bool ipv6) override
    {
        return true;
    }

    // Every DNS setting, --dns and --dhcp-option DNS/DOMAIN alike: the core
    // gives DOMAIN as split domains of the server or as search domains, and
    // the engine takes either as a domain of the network.
    bool tun_builder_set_dns_options(const DnsOptions &dns) override
    {
        return capture->tun_builder_set_dns_options(dns);
    }

    bool tun_builder_set_session_name(const std::string &name) override
    {
        return true;
    }

    bool tun_builder_set_remote_address(const std::string &address, bool ipv6) override
    {
        return true;
    }

    // The settings go to the engine, which brings up its stack with them; the
    // core gets a copy of the packet socket (it closes its copy on teardown).
    int tun_builder_establish() override
    {
        say("tun " + std::to_string(capture->mtu > 0 ? capture->mtu : 1500));
        for (const auto &address : capture->tunnel_addresses)
            say("address " + address.address + "/" + std::to_string(address.prefix_length));
        for (const auto &route : capture->add_routes)
            say("route " + route.address + "/" + std::to_string(route.prefix_length));
        for (const auto &[priority, server] : capture->dns_options.servers)
        {
            for (const auto &address : server.addresses)
                say("dns " + address.address);
            for (const auto &domain : server.domains)
                say("domain " + domain.domain);
        }
        for (const auto &domain : capture->dns_options.search_domains)
            say("domain " + domain.domain);
        say("established");
#if defined(_WIN32)
        return 0; // PacketTun has the socket
#else
        // Room for a burst each way. The engine sets the same on its socket,
        // which this end shares; a datagram socket on macOS otherwise holds
        // 4 KiB, two packets, and a write past that fails with ENOBUFS.
        const int size = 4 << 20;
        ::setsockopt(packet_fd, SOL_SOCKET, SO_RCVBUF, &size, sizeof(size));
        ::setsockopt(packet_fd, SOL_SOCKET, SO_SNDBUF, &size, sizeof(size));
        return ::dup(packet_fd);
#endif
    }

    bool tun_builder_persist() override
    {
        return false;
    }

    void tun_builder_teardown(bool disconnect) override
    {
    }

    bool socket_protect(openvpn_io::detail::socket_type socket, std::string remote, bool ipv6) override
    {
        return true;
    }

    bool pause_on_connection_timeout() override
    {
        return false;
    }

    void event(const ClientAPI::Event &ev) override
    {
        if (ev.name == "DYNAMIC_CHALLENGE")
        {
            // OpenVPN 3 ends this connection. A new client must handle CRV1.
            // The cookie can contain the login and server state: stdout is the
            // private engine pipe, stderr is the application log.
            say("challenge " + ev.info);
            return;
        }
        else if (ev.name == "INFO" && ev.info.rfind("CR_TEXT:", 0) == 0)
        {
            if (waiting_for_code.exchange(true))
            {
                failed = true;
                say("error repeated pending OTP request");
            }
            else
                say("otp");
            return;
        }
        // A login without a client certificate that stalls once the server
        // showed its own: see cert_wanted.
        if (ev.name == "RECONNECTING" || ev.name == "DISCONNECTED")
        {
            if (no_client_cert && server_verified && !progressed)
                cert_wanted();
            ++attempt;
            server_verified = false;
        }
        else if (ev.name != "RESOLVE" && ev.name != "WAIT" && ev.name != "CONNECTING")
            progressed = true;
        if (ev.name == "CONNECTED")
            say("connected");
        else if (ev.name == "RECONNECTING")
            say("reconnecting");
        else if (ev.fatal)
        {
            failed = true;
            say("error " + ev.name + (ev.info.empty() ? "" : ": " + ev.info));
            // The core reports AUTH_FAILED and the like but keeps connect()
            // waiting; stop() is posted to its loop, from outside it.
            std::thread([this] { stop(); }).detach();
        }
        std::cerr << "ovpn: event " << ev.name << (ev.info.empty() ? "" : " " + ev.info) << std::endl;
    }

    void acc_event(const ClientAPI::AppCustomControlMessageEvent &) override
    {
    }

    void log(const ClientAPI::LogInfo &info) override
    {
        // The server's certificate checked: a server that wants a client
        // certificate, which this login lacks, goes silent from here.
        // The TLS handshake done: what is slow from here is the server's own
        // (a login it checks at length, a push to a phone), not this.
        if (info.text.rfind("SSL Handshake", 0) == 0)
            progressed = true;
        if (no_client_cert && info.text.rfind("VERIFY OK: depth=0", 0) == 0)
        {
            server_verified = true;
            progressed = false;
            const unsigned at = attempt;
            std::thread([this, at] {
                std::this_thread::sleep_for(std::chrono::seconds(20));
                if (attempt == at && server_verified && !progressed)
                    cert_wanted();
            }).detach();
        }
        // The TLS state machine's steps (sslDebugLevel 1, see main): noise.
        if (info.text.rfind("SSL state (", 0) == 0)
            return;
        // The core reports each packet the packet socket did not take: a
        // count every few seconds, not a line per packet.
        if (info.text.rfind("TUN write", 0) == 0)
        {
            std::lock_guard<std::mutex> lock(tun_write_mutex);
            ++tun_write_errors;
            const auto now = std::chrono::steady_clock::now();
            if (now - tun_write_reported < std::chrono::seconds(10))
                return;
            std::string text = info.text;
            while (!text.empty() && text.back() == '\n')
                text.pop_back();
            std::cerr << "ovpn: " << text << " (" << tun_write_errors << " packet(s) since the last report)" << std::endl;
            tun_write_errors = 0;
            tun_write_reported = now;
            return;
        }
        std::cerr << "ovpn: " << info.text;
        if (info.text.empty() || info.text.back() != '\n')
            std::cerr << std::endl;
    }

    // The core's External PKI (--external-pki): the certificate and each
    // signature come from the engine, which reaches the hardware key. The
    // core's thread waits here for the answer on stdin (see main's watcher).
    void external_pki_cert_request(ClientAPI::ExternalPKICertRequest &req) override
    {
        const std::string reply = ask_engine("pki-cert");
        std::string certs;
        if (!pki_answer(reply, "pki-cert ", certs, req))
            return;
        // The certificate, then the CAs to send after it (the intermediate
        // the server may not hold): base64 DER each, space-separated. The
        // core takes PEM; it sends the chain as extra-certs, unless the
        // profile has its own.
        std::istringstream fields(certs);
        std::string der;
        bool leaf = true;
        while (fields >> der)
        {
            std::string pem = "-----BEGIN CERTIFICATE-----\n";
            for (size_t at = 0; at < der.size(); at += 64)
                pem += der.substr(at, 64) + "\n";
            pem += "-----END CERTIFICATE-----\n";
            if (leaf)
                req.cert = pem;
            else
                req.supportingChain += pem;
            leaf = false;
        }
    }

    void external_pki_sign_request(ClientAPI::ExternalPKISignRequest &req) override
    {
        const auto field = [](const std::string &value) { return value.empty() ? std::string("-") : value; };
        const std::string reply = ask_engine("pki-sign " + field(req.algorithm) + " " + field(req.hashalg) + " " + field(req.saltlen) + " " + req.data);
        std::string sig;
        if (pki_answer(reply, "pki-sig ", sig, req))
            req.sig = sig;
    }

    // The engine's answer to a pki-* request, from the stdin watcher; false
    // when no request waits for one.
    bool deliver_pki(const std::string &line)
    {
        std::lock_guard<std::mutex> lock(pki_mutex);
        if (!pki_waiting)
            return false;
        pki_reply = line;
        pki_answered = true;
        pki_cv.notify_all();
        return true;
    }

    // stdin closed: a request still waiting gets no answer.
    void engine_gone()
    {
        std::lock_guard<std::mutex> lock(pki_mutex);
        pki_closed = true;
        pki_cv.notify_all();
    }

    void submit_code(const std::string &code)
    {
        if (waiting_for_code.exchange(false) && !code.empty())
            post_cc_msg("CR_RESPONSE," + base64->encode(code));
    }

    // A fatal event ended the session (AUTH_FAILED and the like).
    std::atomic<bool> failed{false};

    // The profile has no client certificate (setenv CLIENT_CERT 0).
    std::atomic<bool> no_client_cert{false};

    // The handshake went quiet after the server's certificate, with no client
    // certificate to give: a server that wants one drops the session without
    // a word the core reports, and the core waits or retries in silence. The
    // engine is told why it may be (a "hint" it reports as the reason), and
    // this session ends; the engine starts the next one.
    void cert_wanted()
    {
        if (hinted.exchange(true))
            return;
        say("hint the server went silent after its certificate: it may want a client certificate, "
            "which this profile does not have (on a hardware key? turn on \"Certificate on a hardware key\")");
        std::thread([this] { stop(); }).detach();
    }

  private:
    std::string ask_engine(const std::string &request)
    {
        std::unique_lock<std::mutex> lock(pki_mutex);
        if (pki_closed)
            return "pki-error the engine is gone";
        pki_waiting = true;
        pki_answered = false;
        lock.unlock();
        say(request);
        lock.lock();
        pki_cv.wait(lock, [this] { return pki_answered || pki_closed; });
        pki_waiting = false;
        return pki_answered ? pki_reply : "pki-error the engine is gone";
    }

    // Reads "<prefix><value>" into value, or reports the engine's error.
    static bool pki_answer(const std::string &reply, const std::string &prefix, std::string &value, ClientAPI::ExternalPKIRequestBase &req)
    {
        if (reply.rfind(prefix, 0) == 0 && reply.size() > prefix.size())
        {
            value = reply.substr(prefix.size());
            return true;
        }
        req.error = true;
        req.errorText = reply.rfind("pki-error ", 0) == 0 ? reply.substr(10) : "unexpected answer from the engine";
        return false;
    }

    std::atomic<bool> server_verified{false};
    std::atomic<bool> progressed{false};
    std::atomic<unsigned> attempt{0};
    std::atomic<bool> hinted{false};

    std::mutex pki_mutex;
    std::condition_variable pki_cv;
    bool pki_waiting = false;
    bool pki_answered = false;
    bool pki_closed = false;
    std::string pki_reply;
    std::atomic<bool> waiting_for_code{false};
#if defined(__APPLE__)
    TunBuilderClient::ClientConfig::Ptr packet_factory;
#endif
    int packet_fd;
    std::mutex tun_write_mutex;
    unsigned long tun_write_errors = 0;
    std::chrono::steady_clock::time_point tun_write_reported;
    unsigned short packet_port;
    std::string token;
    TunBuilderCapture::Ptr capture;
};

// Ends the process without running destructors: the thread watching stdin
// still holds the client.
[[noreturn]] void quit(int code)
{
    std::cout.flush();
    std::cerr.flush();
    std::_Exit(code);
}

[[noreturn]] void fail(const std::string &message)
{
    say("error " + message);
    quit(1);
}

} // namespace

int main(int argc, char *argv[])
{
    std::string config_path, server, port, proto, otp_mode, external_pki;
    int packet_fd = -1, packet_port = 0;
#if !defined(_WIN32)
    // Whatever signal state the parent left (a job started in the background
    // has SIGINT ignored, and the children inherit that), SIGTERM ends us.
    std::signal(SIGTERM, [](int) { std::_Exit(0); });
    std::signal(SIGINT, [](int) { std::_Exit(0); });
    std::signal(SIGHUP, [](int) { std::_Exit(0); });
#endif
    for (int i = 1; i + 1 < argc; i += 2)
    {
        const std::string flag = argv[i];
        if (flag == "--config")
            config_path = argv[i + 1];
        else if (flag == "--packet-fd")
            packet_fd = std::atoi(argv[i + 1]);
        else if (flag == "--packet-udp")
            packet_port = std::atoi(argv[i + 1]);
        else if (flag == "--otp-mode")
            otp_mode = argv[i + 1];
        else if (flag == "--external-pki")
            external_pki = argv[i + 1];
        else if (flag == "--server")
            server = argv[i + 1];
        else if (flag == "--port")
            port = argv[i + 1];
        else if (flag == "--proto")
            proto = argv[i + 1];
    }
#if defined(_WIN32)
    if (config_path.empty() || packet_port <= 0 || packet_port > 65535)
        fail("usage: uniray-ovpn --config <file.ovpn> --packet-udp <port>");
#else
    if (config_path.empty() || packet_fd < 0)
        fail("usage: uniray-ovpn --config <file.ovpn> --packet-fd <fd>");
#endif

    std::ifstream file(config_path);
    if (!file)
        fail("cannot read the profile");
    std::stringstream profile;
    profile << file.rdbuf();
    file.close();
    std::remove(config_path.c_str());

    std::string username, password, cookie;
    std::getline(std::cin, username);
    std::getline(std::cin, password);
    std::getline(std::cin, cookie);
    // stdin closed before the session even began: the engine is gone.
    if (std::cin.eof())
        quit(0);
    std::string token;
    if (packet_port > 0)
        std::getline(std::cin, token);
    if (packet_port > 0 && token.empty())
        fail("no token for the packet socket");

    Client client(packet_fd, static_cast<unsigned short>(packet_port), token);

    ClientAPI::Config config;
    config.content = profile.str();
    // The engine reconnects on its own terms; the core retries within a session.
    if (!otp_mode.empty())
    {
        config.info = true;
        config.ssoMethods = "crtext";
    }
    config.connTimeout = 0;
    config.retryOnAuthFailed = false;
    // The TLS layer's info lines, as OpenVPN 3 logged them before 3.10:
    // "VERIFY OK: depth=N" for the server's certificate (see cert_wanted) and
    // the TLS alerts. With 0, its default, the core keeps them to itself.
    config.sslDebugLevel = 1;
    // A profile with no client certificate logs in with the user name and
    // password alone, as OpenVPN 2 does; the core wants one ("Missing External
    // PKI alias") unless the profile says setenv CLIENT_CERT 0. With a
    // hardware key that certificate comes through External PKI instead.
    if (!external_pki.empty())
        config.externalPkiAlias = external_pki;
    else
    {
        const std::string text = profile.str();
        const bool has_cert = text.find("<cert>") != std::string::npos || text.find("<pkcs12>") != std::string::npos
                              || text.find("\ncert ") != std::string::npos || text.find("\npkcs12 ") != std::string::npos
                              || text.rfind("cert ", 0) == 0;
        if (!has_cert)
        {
            config.content += "\nsetenv CLIENT_CERT 0\n";
            config.disableClientCert = true;
            client.no_client_cert = true;
        }
    }
    config.serverOverride = server;
    config.portOverride = port;
    config.protoOverride = proto;
    const ClientAPI::EvalConfig eval = client.eval_config(config);
    if (eval.error)
        fail("the profile: " + eval.message);
    if (!external_pki.empty() && !eval.externalPki)
        std::cerr << "ovpn: the profile has its own certificate and key; the hardware key is not used" << std::endl;
    if (!eval.autologin || !cookie.empty())
    {
        ClientAPI::ProvideCreds creds;
        creds.username = username;
        creds.password = password;
        const bool challenge = !cookie.empty() || !eval.staticChallenge.empty();
        if (challenge || otp_mode == "code" || otp_mode == "append")
        {
            if (otp_mode.empty())
                fail("the server asks for a one-time code, and none is set");
            say("otp");
            std::string code;
            if (!std::getline(std::cin, code) || code.empty())
                fail("no one-time code received");
            if (challenge)
            {
                creds.dynamicChallengeCookie = cookie;
                creds.response = code;
            }
            else if (otp_mode == "append")
                creds.password += code;
            else
                creds.password = code;
        }
        const ClientAPI::Status status = client.provide_creds(creds);
        if (status.error)
            fail("the credentials: " + status.message);
    }

    // stdin closing (the engine is gone) stops the session; should the core
    // not wind down by itself (it may sit in a resolve or a reconnect wait),
    // the process ends anyway.
    std::thread watcher([&client] {
        std::string line;
        while (std::getline(std::cin, line))
        {
            if (!line.empty() && line.back() == '\r')
                line.pop_back();
            if (line.rfind("pki-", 0) == 0)
                client.deliver_pki(line);
            else
                client.submit_code(line);
        }
        client.engine_gone();
        client.stop();
        std::this_thread::sleep_for(std::chrono::seconds(3));
        quit(client.failed ? 1 : 0);
    });
    watcher.detach();

    ClientAPI::Status status = client.connect();
    if (client.failed)
        quit(1);
    if (status.error)
        fail(status.status + (status.message.empty() ? "" : ": " + status.message));
    quit(0);
}
