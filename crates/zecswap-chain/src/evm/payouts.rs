use alloy::sol;

use super::{Address, B256, Settlement};
use crate::Error;

sol! {
    #[sol(rpc)]
    interface IPayoutTargets {
        function VAULT_LOGIC() external view returns (address);
        function vaultOf(bytes32 id) external view returns (address);
    }

    #[sol(rpc)]
    interface IFiatToken {
        function isBlacklisted(address account) external view returns (bool);
        function paused() external view returns (bool);
    }
}

impl Settlement {
    pub async fn pays_out_to(&self, id: B256, to: Address) -> Result<bool, Error> {
        let contract = self.contract();
        let targets = IPayoutTargets::new(contract, &self.provider);
        let logic = targets
            .VAULT_LOGIC()
            .call()
            .await
            .map_err(Error::contract)?;
        let vault = targets.vaultOf(id).call().await.map_err(Error::contract)?;
        let railgun = self.railgun().await?;
        Ok(!to.is_zero() && ![contract, railgun, logic, vault].contains(&to))
    }

    pub async fn fiat_token_pays(&self, token: Address, to: Address) -> Result<bool, Error> {
        let fiat = IFiatToken::new(token, &self.provider);
        let blacklisted = fiat
            .isBlacklisted(to)
            .call()
            .await
            .map_err(Error::contract)?;
        let paused = fiat.paused().call().await.map_err(Error::contract)?;
        Ok(!blacklisted && !paused)
    }
}
