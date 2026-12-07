//! Local keygen result popup for [`super::WalletPanel`].
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

use super::WalletPanel;
use crate::components::shared::theme;

impl WalletPanel {
    pub(super) fn render_keygen_popup(&self, frame: &mut Frame, area: Rect) {
        let Some(ref result) = self.keygen_result else {
            return;
        };

        let popup_w = 60u16;
        let popup_h = 11u16;
        let popup_x = area.x + (area.width.saturating_sub(popup_w)) / 2;
        let popup_y = area.y + (area.height.saturating_sub(popup_h)) / 2;
        let popup = Rect::new(popup_x, popup_y, popup_w, popup_h).intersection(area);

        frame.render_widget(Clear, popup);
        let block = theme::panel_block("New Key (local)", true);
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        let label_style = theme::dim_style();
        let value_style = theme::accent_style();
        let warning_style = theme::warning_style();

        let body = Paragraph::new(vec![
            Line::from(vec![
                Span::styled("Seed:   ", label_style),
                Span::styled(result.master_seed.as_str(), warning_style),
            ]),
            Line::from(vec![
                Span::styled("Addr:   ", label_style),
                Span::styled(result.account_id.as_str(), value_style),
            ]),
            Line::from(vec![
                Span::styled("PubKey: ", label_style),
                Span::styled(result.public_key.as_str(), theme::secondary_style()),
            ]),
            Line::from(vec![
                Span::styled("Type:   ", label_style),
                Span::raw(result.key_type.as_str()),
                Span::raw("  Seed hex: "),
                Span::raw(result.master_seed_hex.as_str()),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                "⚠ Save the seed offline!  Set XRPL_SEED=<seed>",
                warning_style.bold(),
            )),
            Line::from(Span::styled(
                "   to activate · Esc to dismiss · g new key",
                theme::secondary_style(),
            )),
        ]);
        frame.render_widget(body, inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::components::Component;
    use crate::xrpl::GeneratedWalletKeys;

    fn popup_rendered(panel: &WalletPanel, width: u16, height: u16) -> String {
        crate::test_support::render_to_string(width, height, |frame| {
            panel.render_keygen_popup(frame, frame.area())
        })
    }

    fn keygen_result() -> GeneratedWalletKeys {
        GeneratedWalletKeys {
            master_seed: "sEdTestOnlySeedValue".into(),
            master_seed_hex: "DEADBEEF01".into(),
            account_id: "rTestAccountAddress123".into(),
            public_key: "aTestPublicKey99".into(),
            key_type: "ed25519".into(),
        }
    }

    /// TC-168: keygen popup empty / seed+address+pubkey+warning
    #[test]
    fn keygen_popup_renders_seed_address_pubkey_and_offline_warning() {
        // No keygen result yet: nothing renders.
        let empty_panel = WalletPanel::new(false);
        assert!(popup_rendered(&empty_panel, 80, 24).trim().is_empty());

        let mut panel = WalletPanel::new(false);
        panel
            .update(&Action::GenerateWalletKeysOk(keygen_result()))
            .unwrap();

        let out = popup_rendered(&panel, 100, 24);
        assert!(out.contains("New Key (local)"));
        for value in [
            "sEdTestOnlySeedValue",
            "rTestAccountAddress123",
            "aTestPublicKey99",
            "ed25519",
            "DEADBEEF01",
        ] {
            assert!(out.contains(value), "{value} missing from popup:\n{out}");
        }
        assert!(out.contains("Save the seed offline!"));
        assert!(out.contains("Set XRPL_SEED=<seed>"));
        // `g` regenerates (it does not dismiss); only Esc dismisses.
        assert!(out.contains("Esc to dismiss"));
        assert!(!out.contains("Esc / g"));

        // Seed is not left on screen across a network switch (TC-213).
        panel
            .update(&Action::NetworkChange(crate::network::Network::Devnet))
            .unwrap();
        assert!(popup_rendered(&panel, 100, 24).trim().is_empty());
    }

    /// A terminal narrower/shorter than the popup must clip, not panic.
    ///
    /// TC-362
    #[test]
    fn keygen_popup_narrow_terminal_does_not_panic() {
        let mut panel = WalletPanel::new(false);
        panel
            .update(&Action::GenerateWalletKeysOk(keygen_result()))
            .unwrap();
        for (w, h) in [(40, 24), (40, 6), (5, 3)] {
            popup_rendered(&panel, w, h);
        }
    }
}
