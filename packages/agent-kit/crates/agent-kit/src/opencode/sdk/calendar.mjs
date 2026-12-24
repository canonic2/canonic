// Resolve schedules using an application-selected Effect runtime and
// OpenCode lifecycle. Never consult the machine clock or its default zone.
const invalid = () => { throw new RangeError("Invalid automation schedule") }
function instant(value) {
  if (!Number.isSafeInteger(value) || !Number.isFinite(new Date(value).getTime())) invalid()
  return value
}
function dateAndOffset(text) {
  const suffix = /(z|[+-][0-9]{2}:?[0-9]{2})$/i.exec(text)
  const raw = suffix ? text.slice(0, suffix.index) : text
  if (!/^\d{4}-\d{2}-\d{2}[ t]\d{2}:\d{2}(:\d{2}(\.\d+)?)?$/i.test(raw)) invalid()
  const [stamp, fraction = ""] = raw.split(".")
  const seconds = stamp.length === 16 ? ":00" : ""
  const normalized = stamp.toUpperCase().replace(" ", "T") + seconds + "." + (fraction + "000").slice(0, 3) + "Z"
  const utc = new Date(normalized)
  if (!Number.isFinite(utc.getTime()) || utc.toISOString() !== normalized) invalid()
  if (!suffix) return { utc }
  const offset = suffix[1].replace(":", "")
  if (offset.length === 1) return { utc, offset: 0 }
  const hours = Number(offset.slice(1, 3))
  const minutes = Number(offset.slice(3))
  if (hours >= 24 || minutes >= 60) invalid()
  return { utc, offset: (offset.startsWith("-") ? -1 : 1) * (hours * 60 + minutes) }
}

export function calendar({ DateTime, Cron, Option, Result, lifecycle }) {
  function zone(name) {
    if (typeof name !== "string" || !name) invalid()
    const selected = DateTime.zoneMakeNamed(name)
    if (Option.isNone(selected)) invalid()
    return selected.value
  }
  function duration(text) {
    if (typeof text !== "string") invalid()
    let value
    try { value = lifecycle.millis(text) } catch { invalid() }
    if (!Number.isSafeInteger(value) || value <= 0) invalid()
    return value
  }
  function time(text, name, now) {
    instant(now)
    if (typeof text !== "string") invalid()
    const selected = zone(name)
    const trimmed = text.trim()
    if (/^in\s/i.test(trimmed)) return instant(now + duration(trimmed.slice(2).trim()))
    const { utc, offset } = dateAndOffset(trimmed)
    if (offset !== undefined) return instant(utc.getTime() - offset * 60000)
    const local = DateTime.makeZoned(utc, { timeZone: selected, adjustForTimeZone: true })
    if (Option.isNone(local)) invalid()
    return instant(DateTime.toEpochMillis(local.value))
  }
  function following(trigger, name, phase, now) {
    instant(phase)
    instant(now)
    if (trigger.type === "every") {
      const period = duration(trigger.every)
      return instant(now < phase ? phase : phase + (Math.floor((now - phase) / period) + 1) * period)
    }
    if (trigger.type !== "cron") invalid()
    const plan = Cron.parse(trigger.cron, zone(name))
    if (Result.isFailure(plan) || plan.success.seconds.size !== 1) invalid()
    const due = instant(lifecycle.nextCron(plan.success, now))
    if (due <= now) invalid()
    return due
  }
  // Call only for a new or replaced trigger. The host chooses floors.
  function resolve(input, now, fallbackZone, minimumMs) {
    instant(now)
    const trigger = structuredClone(input.trigger)
    const tz = trigger.type === "event" ? fallbackZone : trigger.tz ?? fallbackZone
    zone(tz)
    const result = { trigger, tz }
    if (trigger.type !== "event") {
      const due = trigger.type === "at" ? time(trigger.at, tz, now) : following(trigger, tz, now, now)
      if (due <= now) invalid()
      if (trigger.type === "every" &&
        (!Number.isSafeInteger(minimumMs) || minimumMs < 0 || due - now < minimumMs)) invalid()
      if (trigger.type === "at" && /^in\s/i.test(trigger.at.trim())) trigger.at = new Date(due).toISOString()
      result.nextDueAt = due
    }
    if (input.expires !== undefined) {
      result.expires = time(input.expires, tz, now)
      if (result.expires < (result.nextDueAt ?? now)) invalid()
    }
    if (input.timeout !== undefined) {
      if (input.action.type === "prompt") invalid()
      result.timeoutMs = duration(input.timeout)
    }
    return result
  }
  return { time, duration, following, resolve }
}
