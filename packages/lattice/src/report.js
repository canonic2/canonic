/**
 * @file Delivery error reporting and batch result validation shared by the
 * store and the collection. Pure; importing it has no effects.
 */

/**
 * Reports an error through the platform's `reportError` when it exists, and
 * otherwise, or when that throws, rethrows it from a microtask so it surfaces
 * as uncaught. Never throws itself.
 * @param {unknown} error The error to report.
 * @returns {void}
 */
export function fallback(error) {
  if (typeof reportError === 'function') {
    try {
      reportError(error);
      return;
    } catch {
      // The platform reporter failed; surface the original error instead.
    }
  }
  queueMicrotask(() => {
    throw error;
  });
}

/**
 * Reports a delivery error, sending a thrown reporter error to the fallback.
 * @param {(error: unknown) => void} report The configured error reporter.
 * @param {unknown} error The error from a subscription.
 * @returns {void}
 */
export function deliverError(report, error) {
  try {
    report(error);
  } catch (failure) {
    fallback(failure);
  }
}

/**
 * Tells whether a value has a `then` method, as promises and thenables do.
 * Reading `then` may throw; callers run this where a throw is handled.
 * @param {unknown} value The value a batch callback returned.
 * @returns {boolean} Whether it is a thenable.
 */
export function isThenable(value) {
  return (
    value !== null &&
    (typeof value === 'object' || typeof value === 'function') &&
    typeof (/** @type {{ then?: unknown }} */ (value).then) === 'function'
  );
}
