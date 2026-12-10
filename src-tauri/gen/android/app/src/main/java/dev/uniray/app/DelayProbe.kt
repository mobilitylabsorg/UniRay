package dev.uniray.app

import android.content.Context
import android.net.Network
import android.os.ParcelFileDescriptor
import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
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
  /** libXray's pingBatch takes at most this many configs. */
  const val BATCH = 5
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
   * HTTP delays of the Xray [configs] through [XrayCore.pingBatch], in rounds
   * of [BATCH]. While the VPN is up [connected], the core's sockets and its
   * DNS go by the real network, not the tunnel. Not for two at once: the core's
   * dialer is the process's.
   */
  @Synchronized
  fun httpDelays(context: Context, configs: List<String>, url: String, timeoutSeconds: Int, connected: Boolean): List<Long> {
    val network = if (connected) UnderlyingNetwork.network(context) else null
    // Probing through the tunnel would be a lie: no network, no test.
    if (connected && network == null) return configs.map { -1L }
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
    try {
      return warmMedian(configs.size) { indexes ->
        val delays = LongArray(indexes.size) { -1L }
        for (start in indexes.indices step BATCH) {
          val chunk = indexes.subList(start, minOf(start + BATCH, indexes.size))
          try {
            val got = XrayCore.pingBatch(chunk.map { configs[it] }, url, timeoutSeconds)
            for ((offset, delay) in got.withIndex()) delays[start + offset] = delay
          } catch (e: Exception) {
            // These stay failed.
          }
        }
        delays.toList()
      }
    } finally {
      bound = null
      if (dnsSet) LibXray.resetDNS()
    }
  }
}
