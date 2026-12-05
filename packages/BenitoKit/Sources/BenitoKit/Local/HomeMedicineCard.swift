import Foundation

/// Visibility policy for the Home screen's single Medicine card.
public enum HomeMedicineCard {
    /// Returns whether the latest dose is less than 24 hours old at the supplied time.
    public static func isVisible(lastDoseAt: Date?, now: Date) -> Bool {
        guard let lastDoseAt else { return false }
        return now.timeIntervalSince(lastDoseAt) < 24 * 60 * 60
    }
}
