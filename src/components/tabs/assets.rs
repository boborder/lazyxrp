use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
};

use crate::{
    action::Action,
    components::{
        Component,
        panels::ledger_objects::{LedgerObjectFilter, LedgerObjectsPanel},
        tabs::nft::NftTab,
    },
};

pub struct AssetsTab {
    nft: NftTab,
    objects: LedgerObjectsPanel,
    pay: LedgerObjectsPanel,
    escrow: LedgerObjectsPanel,
    focus_index: usize,
    /// Drawn rect per focus slot (nft, objects, pay, escrow).
    areas: [Rect; 4],
    action_tx: Option<tokio::sync::mpsc::UnboundedSender<Action>>,
}

impl AssetsTab {
    pub fn new() -> Self {
        let mut nft = NftTab::default();
        nft.is_focused = true;
        Self {
            nft,
            objects: LedgerObjectsPanel::new("Objects", LedgerObjectFilter::MiscObjects),
            pay: LedgerObjectsPanel::new("Pay channels", LedgerObjectFilter::PayChannelOnly),
            escrow: LedgerObjectsPanel::new("Escrows", LedgerObjectFilter::EscrowOnly),
            focus_index: 0,
            areas: [Rect::default(); 4],
            action_tx: None,
        }
    }

    fn update_focus(&mut self) {
        self.nft.is_focused = self.focus_index == 0;
        self.objects.is_focused = self.focus_index == 1;
        self.pay.is_focused = self.focus_index == 2;
        self.escrow.is_focused = self.focus_index == 3;
    }
}

impl Component for AssetsTab {
    fn init(&mut self) -> color_eyre::Result<()> {
        self.nft.init()
    }

    fn register_action_handler(
        &mut self,
        action_tx: tokio::sync::mpsc::UnboundedSender<Action>,
    ) -> color_eyre::Result<()> {
        self.action_tx = Some(action_tx);
        Ok(())
    }

    fn update(&mut self, action: &Action) -> color_eyre::Result<Option<Action>> {
        if crate::components::cycle_focus(action, &mut self.focus_index, 4, &self.areas) {
            self.update_focus();
        }

        let tx = self.action_tx.as_ref();
        crate::components::update_children(
            &mut [
                &mut self.nft,
                &mut self.objects,
                &mut self.pay,
                &mut self.escrow,
            ],
            action,
            tx,
        )
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) -> color_eyre::Result<()> {
        let [a, b, c, d] = Layout::vertical([
            Constraint::Percentage(30),
            Constraint::Percentage(30),
            Constraint::Percentage(20),
            Constraint::Percentage(20),
        ])
        .areas(area);
        self.areas = [a, b, c, d];

        self.nft.draw(frame, a)?;
        self.objects.draw(frame, b)?;
        self.pay.draw(frame, c)?;
        self.escrow.draw(frame, d)?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    /// TC-159: Assets focus cycles forward
    #[test]
    fn focus_next_cycles_nft_objects_pay_and_escrow() -> color_eyre::Result<()> {
        let mut tab = AssetsTab::new();
        let expected = [
            (0, true, false, false, false),
            (1, false, true, false, false),
            (2, false, false, true, false),
            (3, false, false, false, true),
            (0, true, false, false, false),
        ];

        for (index, nft, objects, pay, escrow) in expected {
            assert_eq!(tab.focus_index, index);
            assert_eq!(tab.nft.is_focused, nft);
            assert_eq!(tab.objects.is_focused, objects);
            assert_eq!(tab.pay.is_focused, pay);
            assert_eq!(tab.escrow.is_focused, escrow);
            tab.update(&Action::FocusNext)?;
        }

        // backward from the first panel wraps to escrow
        let mut tab = AssetsTab::new();
        tab.update(&Action::FocusPrev)?;
        assert_eq!(tab.focus_index, 3);
        assert!(!tab.nft.is_focused);
        assert!(tab.escrow.is_focused);
        Ok(())
    }
}
