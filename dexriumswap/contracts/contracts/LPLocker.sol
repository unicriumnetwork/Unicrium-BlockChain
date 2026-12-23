// SPDX-License-Identifier: MIT
pragma solidity ^0.8.19;

interface IERC20 {
    function transferFrom(address from, address to, uint256 amount) external returns (bool);
    function transfer(address to, uint256 amount) external returns (bool);
    function balanceOf(address account) external view returns (uint256);
    function totalSupply() external view returns (uint256);
}

/**
 * @title LPLocker - Rugpull Prevention System
 * @notice Lock LP tokens for a specified period to build trust
 * @dev Locked LP tokens cannot be withdrawn until unlock time
 */
contract LPLocker {
    struct Lock {
        uint256 id;
        address lpToken;
        address owner;
        uint256 amount;
        uint256 lockTime;
        uint256 unlockTime;
        bool withdrawn;
    }

    uint256 private _lockGuard = 1;
    uint256 public nextLockId = 1;
    uint256 public constant MIN_LOCK_DURATION = 30 days;
    uint256 public constant MAX_LOCK_DURATION = 365 days * 5; // 5 years max

    mapping(uint256 => Lock) public locks;
    mapping(address => uint256[]) public userLocks;
    mapping(address => uint256[]) public tokenLocks;

    uint256[] public allLockIds;

    event LPLocked(
        uint256 indexed lockId,
        address indexed lpToken,
        address indexed owner,
        uint256 amount,
        uint256 unlockTime
    );

    event LPUnlocked(
        uint256 indexed lockId,
        address indexed lpToken,
        address indexed owner,
        uint256 amount
    );

    event LockExtended(
        uint256 indexed lockId,
        uint256 oldUnlockTime,
        uint256 newUnlockTime
    );

    /**
     * @notice Lock LP tokens
     * @param lpToken Address of the LP token
     * @param amount Amount of LP tokens to lock
     * @param lockDuration Duration in seconds (min 30 days)
     */
    function lockLP(
        address lpToken,
        uint256 amount,
        uint256 lockDuration
    ) external returns (uint256 lockId) {
        require(lpToken != address(0), "Invalid LP token");
        require(amount > 0, "Amount must be > 0");
        require(lockDuration >= MIN_LOCK_DURATION, "Min lock: 30 days");
        require(lockDuration <= MAX_LOCK_DURATION, "Max lock: 5 years");

        // Credit what actually arrives: fee-on-transfer tokens deliver less
        uint256 before = IERC20(lpToken).balanceOf(address(this));
        require(_lockGuard == 1, "LOCKED");
        _lockGuard = 2;
        require(
            IERC20(lpToken).transferFrom(msg.sender, address(this), amount),
            "Transfer failed"
        );
        amount = IERC20(lpToken).balanceOf(address(this)) - before;
        _lockGuard = 1;
        require(amount > 0, "Nothing received");

        lockId = nextLockId++;
        uint256 unlockTime = block.timestamp + lockDuration;

        locks[lockId] = Lock({
            id: lockId,
            lpToken: lpToken,
            owner: msg.sender,
            amount: amount,
            lockTime: block.timestamp,
            unlockTime: unlockTime,
            withdrawn: false
        });

        userLocks[msg.sender].push(lockId);
        tokenLocks[lpToken].push(lockId);
        allLockIds.push(lockId);

        emit LPLocked(lockId, lpToken, msg.sender, amount, unlockTime);
    }

    /**
     * @notice Withdraw LP tokens after lock period
     * @param lockId ID of the lock
     */
    function unlockLP(uint256 lockId) external {
        Lock storage lock = locks[lockId];
        
        require(lock.id != 0, "Lock not found");
        require(lock.owner == msg.sender, "Not owner");
        require(!lock.withdrawn, "Already withdrawn");
        require(_lockGuard == 1, "LOCKED");
        require(block.timestamp >= lock.unlockTime, "Still locked");

        lock.withdrawn = true;

        require(
            IERC20(lock.lpToken).transfer(msg.sender, lock.amount),
            "Transfer failed"
        );

        emit LPUnlocked(lockId, lock.lpToken, msg.sender, lock.amount);
    }

    /**
     * @notice Extend lock duration (can only extend, not reduce)
     * @param lockId ID of the lock
     * @param newUnlockTime New unlock timestamp
     */
    function extendLock(uint256 lockId, uint256 newUnlockTime) external {
        Lock storage lock = locks[lockId];
        
        require(lock.id != 0, "Lock not found");
        require(lock.owner == msg.sender, "Not owner");
        require(!lock.withdrawn, "Already withdrawn");
        require(newUnlockTime > lock.unlockTime, "Can only extend");
        require(newUnlockTime <= block.timestamp + MAX_LOCK_DURATION, "Exceeds max duration");

        uint256 oldUnlockTime = lock.unlockTime;
        lock.unlockTime = newUnlockTime;

        emit LockExtended(lockId, oldUnlockTime, newUnlockTime);
    }

    /**
     * @notice Get all locks for a user
     */
    function getUserLocks(address user) external view returns (Lock[] memory) {
        uint256[] memory ids = userLocks[user];
        Lock[] memory result = new Lock[](ids.length);
        
        for (uint256 i = 0; i < ids.length; i++) {
            result[i] = locks[ids[i]];
        }
        
        return result;
    }

    /**
     * @notice Get all locks for a specific LP token
     */
    function getTokenLocks(address lpToken) external view returns (Lock[] memory) {
        uint256[] memory ids = tokenLocks[lpToken];
        Lock[] memory result = new Lock[](ids.length);
        
        for (uint256 i = 0; i < ids.length; i++) {
            result[i] = locks[ids[i]];
        }
        
        return result;
    }

    /**
     * @notice Get total locked amount for a specific LP token
     */
    function getTotalLocked(address lpToken) external view returns (uint256 total) {
        uint256[] memory ids = tokenLocks[lpToken];
        
        for (uint256 i = 0; i < ids.length; i++) {
            Lock memory lock = locks[ids[i]];
            if (!lock.withdrawn) {
                total += lock.amount;
            }
        }
    }

    /**
     * @notice Get lock percentage for a token (locked / total supply)
     */
    function getLockPercentage(address lpToken) external view returns (uint256) {
        uint256 totalSupply = IERC20(lpToken).totalSupply();
        if (totalSupply == 0) return 0;
        
        uint256 totalLocked = this.getTotalLocked(lpToken);
        return (totalLocked * 100) / totalSupply;
    }

    /**
     * @notice Get all active locks (for transparency)
     */
    function getAllActiveLocks() external view returns (Lock[] memory) {
        uint256 activeCount = 0;
        
        // Count active locks
        for (uint256 i = 0; i < allLockIds.length; i++) {
            if (!locks[allLockIds[i]].withdrawn) {
                activeCount++;
            }
        }
        
        // Build result array
        Lock[] memory result = new Lock[](activeCount);
        uint256 index = 0;
        
        for (uint256 i = 0; i < allLockIds.length; i++) {
            Lock memory lock = locks[allLockIds[i]];
            if (!lock.withdrawn) {
                result[index++] = lock;
            }
        }
        
        return result;
    }

    /**
     * @notice Get total number of locks
     */
    function getTotalLocks() external view returns (uint256) {
        return allLockIds.length;
    }

    /**
     * @notice Check if a lock is still active
     */
    function isLocked(uint256 lockId) external view returns (bool) {
        Lock memory lock = locks[lockId];
        return lock.id != 0 && !lock.withdrawn && block.timestamp < lock.unlockTime;
    }

    /**
     * @notice Get remaining lock time in seconds
     */
    function getRemainingTime(uint256 lockId) external view returns (uint256) {
        Lock memory lock = locks[lockId];
        if (lock.id == 0 || lock.withdrawn || block.timestamp >= lock.unlockTime) {
            return 0;
        }
        return lock.unlockTime - block.timestamp;
    }
}
