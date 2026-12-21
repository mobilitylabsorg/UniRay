package dev.uniray.app

import android.content.Context
import android.net.Network
import android.os.ParcelFileDescriptor
import android.util.Log
import java.io.IOException
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.Socket
import java.net.URL
import java.util.concurrent.Callable
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import libXray.DialerController
import libXray.LibXray

/**
 * Delay tests that are honest while the VPN is up.
 *
 * The app's own sockets go through the tunnel (only the core's are protected),
 * so a plain probe measures the tunnel, not the server. These probes bind
 * their sockets to the real network under the VPN ([UnderlyingNetwork]), as
 * the desktop's do to the physical interface. Each is measured as on the
 * desktop: one warm-up (not counted), then the median of a few ([warmMedian]).
 */
object DelayProbe {
  /** Timed measurements after the warm-up, as the desktop's `PROBE_SAMPLES`. */
  const val SAMPLES = 3
  private const val PARALLEL = 8

  /** The middle of [values] (the mean of the two middle ones for an even count). */
  fun median(values: List<Long>): Long? {
    if (values.isEmpty()) return null
    val sorted = values.sorted()
    val n = sorted.size
    return if (n % 2 == 1) sorted[n / 2] else (sorted[n / 2 - 1] + sorted[n / 2]) / 2
  }

  /**
   * The delay of each of [count] targets, -1 where a test failed. [measure]
   * takes the indexes to test and gives one delay each (negative: failed). A
   * warm-up round pays for connections, DNS and the chain's handshakes and is
   * not counted; a target that fails it is a failure, and is not tested again.
   * The rest get [samples] timed rounds, and their median is the delay (the
   * warm-up's, should every timed one fail).
   */
  fun warmMedian(count: Int, samples: Int = SAMPLES, measure: (List<Int>) -> List<Long>): List<Long> {
    val result = LongArray(count) { -1L }
    val warm = HashMap<Int, Long>()
    val all = (0 until count).toList()
    if (all.isEmpty()) return emptyList()
    val first = measure(all)
    for ((position, index) in all.withIndex()) {
      val delay = first.getOrElse(position) { -1L }
      if (delay >= 0) warm[index] = delay
    }
    val alive = all.filter { it in warm }
    val taken = HashMap<Int, MutableList<Long>>()
    if (alive.isNotEmpty()) {
      repeat(samples) {
        val round = measure(alive)
        for ((position, index) in alive.withIndex()) {
          val delay = round.getOrElse(position) { -1L }
          if (delay >= 0) taken.getOrPut(index) { mutableListOf() }.add(delay)
        }
      }
    }
    for (index in alive) result[index] = median(taken[index].orEmpty()) ?: warm.getValue(index)
    return result.toList()
  }

  /**
   * TCP handshake times to [targets] (`host`, `port`) over the real network
   * under the VPN; the connect only is timed, the name is resolved once, by
   * that network's DNS.
   */
  fun tcpDelays(context: Context, targets: List<Pair<String, Int>>, timeoutMs: Int): List<Long> {
    val network = UnderlyingNetwork.network(context)
    val resolved = HashMap<String, List<InetAddress>>()
    val pool = Executors.newFixedThreadPool(PARALLEL)
    try {
      return warmMedian(targets.size) { indexes ->
        val jobs =
          indexes.map { index ->
            val (host, port) = targets[index]
            pool.submit(Callable { tcpRtt(network, host, port, timeoutMs, resolved) })
          }
        // Each job ends by its own timeouts; the bound is a safety net.
        jobs.map { job ->
          try {
            job.get(2L * timeoutMs + 1000L, TimeUnit.MILLISECONDS)
          } catch (e: Exception) {
            job.cancel(true)
            -1L
          }
        }
      }
    } finally {
      pool.shutdownNow()
    }
  }

  private fun tcpRtt(
    network: Network?,
    host: String,
    port: Int,
    timeoutMs: Int,
    resolved: MutableMap<String, List<InetAddress>>,
  ): Long {
    var addresses = synchronized(resolved) { resolved[host] }
    if (addresses == null) {
      addresses =
        try {
          (if (network != null) network.getAllByName(host) else InetAddress.getAllByName(host)).toList()
        } catch (e: Exception) {
          return -1L
        }
      synchronized(resolved) { resolved[host] = addresses }
    }
    for (address in addresses) {
      val socket = if (network != null) network.socketFactory.createSocket() else Socket()
      try {
        val started = System.nanoTime()
        socket.connect(InetSocketAddress(address, port), timeoutMs)
        return (System.nanoTime() - started) / 1_000_000L
      } catch (e: IOException) {
        // The next address.
      } finally {
        try {
          socket.close()
        } catch (_: IOException) {}
      }
    }
    return -1L
  }

  /** Leaves the core's sockets (in this process) on [network]; null: untouched. */
  @Volatile private var bound: Network? = null
  private var registered = false

  private val controller = DialerController { fd ->
    val network = bound
    if (network == null) {
      true
    } else {
      // A duplicate of the descriptor shares the socket; binding it binds that.
      try {
        val dup = ParcelFileDescriptor.fromFd(fd.toInt())
        try {
          network.bindSocket(dup.fileDescriptor)
          true
        } finally {
          dup.close()
        }
      } catch (e: IOException) {
        false
      }
    }
  }

  /**
   * HTTP delays through a throwaway core: [config] has a SOCKS inbound on each
   * of [ports] that leads to one server, and the answer is each server's
   * delay, -1 where a test failed. As on the desktop, the core is started once
   * and a warm-up request pays for its connection and handshakes; the delay is
   * the median of timed requests reusing that connection ([warmMedian]). While
   * the VPN is up [connected], the core's sockets and its DNS go by the real
   * network, not the tunnel. Not for two at once: the core and its dialer are
   * the process's.
   */
  @Synchronized
  fun httpDelays(context: Context, config: String, ports: List<Int>, url: String, timeoutSeconds: Int, connected: Boolean): List<Long> {
    val failed = ports.map { -1L }
    val network = if (connected) UnderlyingNetwork.network(context) else null
    // Probing through the tunnel would be a lie: no network, no test.
    if (connected && network == null) return failed
    var dnsSet = false
    if (network != null) {
      if (!registered) {
        LibXray.registerDialerController(controller)
        registered = true
      }
      bound = network
      val dns = UnderlyingNetwork.current(context).dns.firstOrNull()
      if (dns != null) {
        try {
          LibXray.setDNS(controller, if (':' in dns) "[$dns]:53" else "$dns:53")
          dnsSet = true
        } catch (_: Exception) {}
      }
    }
    var started = false
    val pool = Executors.newFixedThreadPool(maxOf(1, ports.size))
    try {
      if (XrayCore.run(config) != null) return failed
      started = true
      val timeoutMs = timeoutSeconds * 1000
      if (!ports.all { waitForPort(it, timeoutMs) }) return failed
      return warmMedian(ports.size) { indexes ->
        val jobs = indexes.map { index -> pool.submit(Callable { httpRequest(ports[index], url, timeoutMs) }) }
        jobs.map { job ->
          try {
            job.get(2L * timeoutMs + 1000L, TimeUnit.MILLISECONDS)
          } catch (e: Exception) {
            job.cancel(true)
            -1L
          }
        }
      }
    } finally {
      pool.shutdownNow()
      if (started) XrayCore.stop()
      bound = null
      if (dnsSet) LibXray.resetDNS()
    }
  }

  /** True once something listens on loopback [port], within [timeoutMs]. */
  private fun waitForPort(port: Int, timeoutMs: Int): Boolean {
    val deadline = System.nanoTime() + timeoutMs * 1_000_000L
    while (true) {
      try {
        Socket().use { it.connect(InetSocketAddress("127.0.0.1", port), 500) }
        return true
      } catch (_: IOException) {}
      if (System.nanoTime() >= deadline) return false
      Thread.sleep(50)
    }
  }

  /**
   * One GET of [url] through the SOCKS proxy on [port], whose name the proxy
   * resolves; its milliseconds, -1 when it failed. The body is read to the
   * end and the connection is not closed, so the next request to the same
   * proxy reuses it.
   */
  private fun httpRequest(port: Int, url: String, timeoutMs: Int): Long {
    val proxy = Proxy(Proxy.Type.SOCKS, InetSocketAddress.createUnresolved("127.0.0.1", port))
    return try {
      val started = System.nanoTime()
      val connection = URL(url).openConnection(proxy) as HttpURLConnection
      connection.connectTimeout = timeoutMs
      connection.readTimeout = timeoutMs
      connection.instanceFollowRedirects = false
      val code = connection.responseCode
      (connection.errorStream ?: connection.inputStream).use { it.readBytes() }
      if (code in 200..299) {
        (System.nanoTime() - started) / 1_000_000L
      } else {
        Log.w("DelayProbe", "probe through port $port answered HTTP $code")
        -1L
      }
    } catch (e: Exception) {
      // Not silent: a failure of every server at once (as with plain HTTP
      // refused by the network security policy) must be findable in logcat.
      Log.w("DelayProbe", "probe through port $port failed: $e")
      -1L
    }
  }
}
