package dev.uniray.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class DelayProbeTest {
  @Test
  fun medianOfSamples() {
    assertNull(DelayProbe.median(emptyList()))
    assertEquals(5L, DelayProbe.median(listOf(9, 1, 5)))
    assertEquals(7L, DelayProbe.median(listOf(10, 2, 4, 100)))
  }

  @Test
  fun warmUpIsNotCountedAndMedianOfTheRestIs() {
    // Each target: a slow cold first request, then 30, 10, 20.
    val calls = HashMap<Int, Int>()
    val delays =
      DelayProbe.warmMedian(2) { indexes ->
        indexes.map { index ->
          val n = calls.merge(index, 1, Int::plus)!!
          longArrayOf(0, 900, 30, 10, 20)[n]
        }
      }
    assertEquals(listOf(20L, 20L), delays)
  }

  @Test
  fun aTargetThatFailsTheWarmUpIsAFailureAndNotTestedAgain() {
    val asked = ArrayList<List<Int>>()
    val delays =
      DelayProbe.warmMedian(3) { indexes ->
        asked.add(indexes)
        indexes.map { if (it == 1) -1L else 50L }
      }
    assertEquals(listOf(50L, -1L, 50L), delays)
    assertEquals(listOf(0, 1, 2), asked.first())
    assertEquals(listOf(0, 2), asked.last())
  }

  @Test
  fun theWarmUpStandsInWhenEveryTimedRequestFails() {
    var round = 0
    val delays = DelayProbe.warmMedian(1) { _ -> listOf(if (round++ == 0) 40L else -1L) }
    assertEquals(listOf(40L), delays)
  }

  @Test
  fun aShortAnswerIsFailures() {
    assertEquals(listOf(-1L, -1L), DelayProbe.warmMedian(2) { emptyList() })
  }
}
