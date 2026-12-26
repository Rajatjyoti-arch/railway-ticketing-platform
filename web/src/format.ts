import type { ClassCode, Quota, TripBooking } from "./api";

const zone = { timeZone: "Asia/Kolkata" } as const;
export const isoDay = (value: string | number | Date) => new Date(value).toLocaleDateString("sv-SE", zone);
export const day = (value: string | number) =>
  new Date(value).toLocaleDateString("en-IN", { ...zone, weekday: "short", day: "numeric", month: "short" });
export const time = (value: string) =>
  new Date(value).toLocaleTimeString("en-GB", { ...zone, hour: "2-digit", minute: "2-digit" });
export const rupees = (minor: number) =>
  new Intl.NumberFormat("en-IN", { style: "currency", currency: "INR", maximumFractionDigits: minor % 100 ? 2 : 0 }).format(minor / 100);
export const people = (count: number) => `${count} ${count === 1 ? "passenger" : "passengers"}`;
export const duration = (from: string, to: string) => {
  const minutes = Math.round((Date.parse(to) - Date.parse(from)) / 60000);
  return `${Math.floor(minutes / 60)} h${minutes % 60 ? ` ${minutes % 60} min` : ""}`;
};
export const classes: Record<ClassCode, string> = {
  SL: "Sleeper", "3A": "AC 3 tier", "2A": "AC 2 tier", "1A": "AC first", "3E": "AC 3 economy",
  CC: "Chair car", EC: "Executive chair", FC: "First class", "2S": "Second sitting",
};
export const quotas: Record<Quota, string> = { GENERAL: "General", TATKAL: "Tatkal" };

export function status(trip: Pick<TripBooking, "state" | "payment"> & { refund_minor?: number | null }): { text: string; tone: "go" | "wait" | "stop" } {
  if (trip.state === "CONFIRMED") return { text: "Confirmed", tone: "go" };
  if (trip.state === "HELD") return trip.payment ? { text: "Payment not finished", tone: "wait" } : { text: "Held, not paid", tone: "wait" };
  const ended = trip.state === "CANCELLED" ? "Cancelled" : "Hold ended";
  if (trip.payment === "REFUND_PENDING") return { text: `${ended}, refund on its way`, tone: "wait" };
  if (trip.payment === "REFUNDED") return { text: `${ended}, refunded`, tone: "stop" };
  if (trip.payment === "PAID" && trip.refund_minor === 0) return { text: `${ended}, no refund due`, tone: "stop" };
  if (trip.payment === "REVIEW_REQUIRED" || trip.payment === "PENDING") return { text: `${ended}, checking payment`, tone: "wait" };
  return { text: ended, tone: "stop" };
}

/** Timetabled trains number berths by class, coach and berth, so 103041 is S3-41. Others only count their seats. */
export const inCoach = (seat: number) => seat >= 100000;
export function berth(seat: number): string {
  if (!inCoach(seat)) return String(seat);
  return `${"SBMAHCEDF"[Math.floor(seat / 100000) - 1]}${Math.floor(seat / 1000) % 100}-${seat % 1000}`;
}
/** Where the berth is, from the fixed order in Indian sleeper coaches. */
export function position(seat: number): string | null {
  const kind = Math.floor(seat / 100000), number = seat % 1000;
  if (kind >= 1 && kind <= 3) return ["Side upper", "Lower", "Middle", "Upper", "Lower", "Middle", "Upper", "Side lower"][number % 8]!;
  if (kind === 4) return ["Side upper", "Lower", "Upper", "Lower", "Upper", "Side lower"][number % 6]!;
  return null;
}
