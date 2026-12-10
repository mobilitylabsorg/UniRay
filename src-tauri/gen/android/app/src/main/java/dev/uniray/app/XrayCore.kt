package dev.uniray.app

import libXray.LibXray
import org.json.JSONObject

/**
 * JSON wrapper around libXray's single `invoke` entry point.
 *
 * The core is process-wide: one instance runs at a time.
 */
object XrayCore {
  private const val API_VERSION = 3

  class Response(val success: Boolean, val data: JSONObject?, val error: String)

  private fun invoke(method: String, payload: JSONObject? = null): Response {
    return try {
      val request = JSONObject().put("apiVersion", API_VERSION).put("method", method)
      if (payload != null) request.put("payload", payload)
      val raw = LibXray.invoke(request.toString())
      if (raw.isNullOrEmpty()) {
        return Response(false, null, "empty response from libXray")
      }
      val response = JSONObject(raw)
      Response(
        response.optBoolean("success"),
        response.optJSONObject("data"),
        response.optString("error")
      )
    } catch (e: Exception) {
      Response(false, null, e.message ?: e.toString())
    }
  }

  /** Starts the core with [config]; returns the error, or null on success. */
  fun run(config: String): String? {
    val response = invoke("runXray", JSONObject().put("xrayJson", config))
    return if (response.success) null else response.error.ifEmpty { "the core failed to start" }
  }

  fun stop() {
    invoke("stopXray")
  }
}
