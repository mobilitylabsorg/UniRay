package dev.uniray.app

import android.net.Network
import java.io.Closeable
import java.io.IOException
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import org.json.JSONObject

/**
 * Lets the engine's delay probe reach its server by the real network while
 * the VPN is up. The engine is a separate process whose sockets cannot be
 * bound to that network (only this process's can), so left alone they would
 * enter the tunnel, which has no exception for a server that is not the
 * connected one. Each relay here is a plain forwarder on loopback whose far
 * side is bound to [network]; the probe's config points the engine at it.
 * Nothing is faked: the engine's real handshake and request cross the real
 * network to the real server, only through one extra loopback hop.
 */
class ProbeRelay(private val network: Network) : Closeable {
  private val closers = mutableListOf<Closeable>()

  /** The config with its server's address replaced by a relay's; unchanged when there is nothing to relay. */
  fun redirect(mode: String, config: String): String {
    val json = JSONObject(config)
    when (mode) {
      "awg" -> {
        val awg = json.optJSONObject("awg") ?: return config
        val out = StringBuilder()
        for (line in awg.getString("uapi").split("\n")) {
          if (line.startsWith("endpoint=")) {
            val (host, port) = splitHostPort(line.removePrefix("endpoint="))
            out.append("endpoint=127.0.0.1:").append(udp(host, port)).append('\n')
          } else if (line.isNotEmpty()) {
            out.append(line).append('\n')
          }
        }
        awg.put("uapi", out.toString())
      }
      "naive" -> {
        val naive = json.optJSONObject("naive")?.optJSONObject("config") ?: return config
        val rules = Regex("MAP (\\S+) (\\S+)").matchEntire(naive.optString("host-resolver-rules")) ?: return config
        val proxy = Regex("^(\\w+://[^@]*@)(.+):(\\d+)$").matchEntire(naive.optString("proxy")) ?: return config
        val scheme = proxy.groupValues[1].substringBefore("://")
        val port = proxy.groupValues[3].toInt()
        val target = rules.groupValues[2].trim('[', ']')
        val local = if (scheme == "quic") udp(target, port) else tcp(target, port)
        naive.put("host-resolver-rules", "MAP ${rules.groupValues[1]} 127.0.0.1")
        naive.put("proxy", "${proxy.groupValues[1]}${proxy.groupValues[2]}:$local")
      }
      else -> return config
    }
    return json.toString()
  }

  private fun splitHostPort(text: String): Pair<String, Int> {
    val host = text.substringBeforeLast(':').trim('[', ']')
    return host to text.substringAfterLast(':').toInt()
  }

  private fun track(closer: Closeable) = synchronized(closers) { closers += closer }

  /** A loopback TCP port that forwards to `host:port` over the network. */
  private fun tcp(host: String, port: Int): Int {
    val server = ServerSocket(0, 16, InetAddress.getByName("127.0.0.1"))
    track(server)
    thread(name = "probe-relay-tcp", isDaemon = true) {
      while (true) {
        val near = try { server.accept() } catch (_: IOException) { return@thread }
        thread(name = "probe-relay-conn", isDaemon = true) {
          val far = network.socketFactory.createSocket()
          track(near)
          track(far)
          try {
            far.connect(InetSocketAddress(InetAddress.getByName(host), port), 5000)
            thread(name = "probe-relay-up", isDaemon = true) { pump(near, far) }
            pump(far, near)
          } catch (_: IOException) {
            near.close()
            far.close()
          }
        }
      }
    }
    return server.localPort
  }

  private fun pump(from: Socket, to: Socket) {
    val buffer = ByteArray(16 * 1024)
    try {
      while (true) {
        val n = from.getInputStream().read(buffer)
        if (n < 0) break
        to.getOutputStream().write(buffer, 0, n)
      }
    } catch (_: IOException) {}
    try { to.shutdownOutput() } catch (_: IOException) {}
  }

  /** A loopback UDP port that forwards datagrams to `host:port` over the network, and the answers back. */
  private fun udp(host: String, port: Int): Int {
    val near = DatagramSocket(0, InetAddress.getByName("127.0.0.1"))
    val far = DatagramSocket()
    network.bindSocket(far)
    val target = InetSocketAddress(InetAddress.getByName(host), port)
    track(near)
    track(far)
    val client = AtomicReference<InetSocketAddress?>(null)
    thread(name = "probe-relay-udp-up", isDaemon = true) {
      val buffer = ByteArray(65535)
      while (true) {
        val packet = DatagramPacket(buffer, buffer.size)
        try { near.receive(packet) } catch (_: IOException) { return@thread }
        client.set(InetSocketAddress(packet.address, packet.port))
        try { far.send(DatagramPacket(packet.data, packet.length, target)) } catch (_: IOException) {}
      }
    }
    thread(name = "probe-relay-udp-down", isDaemon = true) {
      val buffer = ByteArray(65535)
      while (true) {
        val packet = DatagramPacket(buffer, buffer.size)
        try { far.receive(packet) } catch (_: IOException) { return@thread }
        val to = client.get() ?: continue
        try { near.send(DatagramPacket(packet.data, packet.length, to)) } catch (_: IOException) {}
      }
    }
    return near.localPort
  }

  override fun close() {
    synchronized(closers) {
      for (closer in closers) try { closer.close() } catch (_: IOException) {}
      closers.clear()
    }
  }
}
