import AppKit

@MainActor
extension NSImage {
    static let menuBarIcon: NSImage = {
        guard let image = Bundle.main.image(forResource: "MenuBarIconTemplate") else {
            return NSImage(systemSymbolName: "cursorarrow.click", accessibilityDescription: "Mousetrap") ?? NSImage()
        }

        image.isTemplate = true
        image.size = NSSize(width: 18, height: 18)
        return image
    }()
}
